use std::error::Error;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{self, Path};
use std::process::{self, Command};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use samtis_core::{Event, ImageId};
use samtis_engine::{Engine, Settings};
use samtis_mount::{Access, Mount};
use samtis_sftp::Servers;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use crate::control::{Control, Request};
use crate::progress::print_line;
use crate::report::Report;
use crate::source::sources;

const PAUSE_BETWEEN_UNMOUNTS: Duration = Duration::from_secs(1);
const FORCED_STOP_TIME_LIMIT: Duration = Duration::from_secs(10);

enum Notice {
    Line(String),
    EngineStopped,
    Signal,
    Unmounted,
}

struct Listener(Sender<Notice>);

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self.0.send(Notice::EngineStopped);
    }
}

#[derive(Clone, Default)]
struct SharedReport(Arc<OnceLock<Mutex<Report>>>);

impl SharedReport {
    fn get(&self) -> MutexGuard<'_, Report> {
        let report = self.0.wait().lock();
        report.unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) fn serve(
    folder: &Path,
    mount: &Path,
    access: Access,
    settings: Settings,
    ssh_config: Option<&Path>,
    list: Option<&Path>,
    addresses: &[String],
) -> Result<(), Box<dyn Error>> {
    allow_many_open_files();
    let ssh_config = ssh_config.map(path::absolute).transpose()?;
    let mut servers = Servers::new(ssh_config);
    let sources = sources(list, addresses, &mut servers)?;
    let (notices, received) = channel();
    let at_mount = |error| format!("{}: {error}", mount.display());
    prepare_mount_folder(mount).map_err(at_mount)?;
    let listener = Listener(notices.clone());
    let report = SharedReport::default();
    let events = report.clone();
    let send_event = move |event: Event, reason: Option<&str>| {
        let reason = reason.map(str::to_string);
        if let Some(line) = events.get().line(&event.kind, reason) {
            let _ = listener.0.send(Notice::Line(line));
        }
    };
    let engine = Arc::new(Engine::start(
        folder,
        sources,
        settings,
        Box::new(send_event),
    )?);
    let _ = report.0.set(Mutex::new(Report::new(engine.images())));
    let (asked, controlled, stopping) = (report.clone(), engine.clone(), notices.clone());
    let control = Control::listen(folder, move |request| {
        match request {
            Request::Status => {}
            Request::Pause(names) => for_images(&controlled, &names, Engine::pause)?,
            Request::Resume(names) => for_images(&controlled, &names, Engine::resume)?,
            Request::Stop => {
                let _ = stopping.send(Notice::Signal);
            }
        }
        Ok(asked.get().status())
    });
    if let Err(error) = &control {
        print_line(&format!("samtis control does not work: {error}"));
    }
    listen_to_signals(notices.clone())?;
    let at_the_end = move || {
        let _ = notices.send(Notice::Unmounted);
    };
    let mounted = Mount::new(engine.clone(), mount, access, at_the_end).map_err(at_mount)?;
    let lines = report.get().start(mount);
    for line in lines {
        print_line(&line);
    }
    engine.start_background();
    let end = wait_for_the_end(&received, &mounted);
    let unmounted = mounted.unmount().map_err(at_mount);
    engine.stop();
    let failures = engine.images().filter_map(|image| {
        let failure = engine.failure(image.id)?;
        Some(report.get().failed_image(image.id, failure))
    });
    let has_crashed = matches!(end, Notice::EngineStopped);
    let crash = has_crashed.then_some("stopped because of an internal error".to_string());
    let failures: Vec<String> = failures.chain(crash).collect();
    if failures.is_empty() {
        Ok(unmounted?)
    } else {
        Err(failures.join(", ").into())
    }
}

fn for_images(
    engine: &Engine,
    names: &[String],
    action: impl Fn(&Engine, ImageId),
) -> Result<(), String> {
    let is_known = |name: &&String| engine.images().any(|image| image.name == **name);
    if let Some(unknown) = names.iter().find(|name| !is_known(name)) {
        return Err(format!("no image is called {unknown}"));
    }
    engine
        .images()
        .filter(|image| names.is_empty() || names.contains(&image.name))
        .for_each(|image| action(engine, image.id));
    Ok(())
}

fn allow_many_open_files() {
    let Rlimit { maximum, .. } = getrlimit(Resource::Nofile);
    let highest = Rlimit {
        current: maximum,
        maximum,
    };
    let _ = setrlimit(Resource::Nofile, highest);
}

fn listen_to_signals(notices: Sender<Notice>) -> io::Result<()> {
    let is_ignored = fs::read_to_string("/proc/self/status")?
        .lines()
        .filter_map(|line| line.strip_prefix("SigIgn:"))
        .filter_map(|ignored| u64::from_str_radix(ignored.trim(), 16).ok())
        .any(|ignored| ignored & 1 << (SIGHUP - 1) != 0);
    let mut signals = Signals::new([SIGINT, SIGTERM])?;
    if !is_ignored {
        signals.handle().add_signal(SIGHUP)?;
    }
    thread::spawn(move || {
        for _ in signals.forever().take(2) {
            let _ = notices.send(Notice::Signal);
        }
        thread::sleep(FORCED_STOP_TIME_LIMIT);
        let _ = writeln!(io::stderr(), "samtis: stopped before everything was saved");
        process::exit(1);
    });
    Ok(())
}

fn wait_for_the_end(received: &Receiver<Notice>, mounted: &Mount) -> Notice {
    let mut next_unmount: Option<Instant> = None;
    loop {
        let notice = match next_unmount {
            Some(time) => received.recv_timeout(time.saturating_duration_since(Instant::now())),
            None => received.recv().map_err(RecvTimeoutError::from),
        };
        let is_first_signal = matches!(notice, Ok(Notice::Signal)) && next_unmount.is_none();
        if is_first_signal || next_unmount.is_some_and(|time| time <= Instant::now()) {
            next_unmount = Some(Instant::now() + PAUSE_BETWEEN_UNMOUNTS);
            let error = mounted.unmount_if_free().err().map(|error| error.kind());
            if error.is_some_and(|error| error != ErrorKind::ResourceBusy) {
                return Notice::Signal;
            }
            if error.is_some() && is_first_signal {
                print_line("still in use, stops when it is free; press Ctrl+C again to stop now");
            }
        }
        match notice {
            Ok(Notice::Line(line)) => print_line(&line),
            Err(RecvTimeoutError::Timeout) => {}
            Ok(Notice::Signal) if is_first_signal => {}
            end => return end.unwrap_or(Notice::EngineStopped),
        }
    }
}

fn prepare_mount_folder(mount: &Path) -> io::Result<()> {
    let state = fs::metadata(mount).map_err(|error| error.kind());
    if state.is_err_and(|error| error == ErrorKind::NotConnected) {
        Command::new("fusermount3")
            .args(["-u", "-z"])
            .arg(mount)
            .status()?;
    }
    fs::create_dir_all(mount)
}
