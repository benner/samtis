use std::error::Error;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::Path;
use std::process::{self, Command};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use samtis_core::{Event, EventKind};
use samtis_engine::{Engine, LocalFile, NamedSource, OnLineLoss};
use samtis_mount::{Access, Mount};
use samtis_sftp::{Sftp, has_password};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use crate::report::Report;

const PAUSE_BETWEEN_UNMOUNTS: Duration = Duration::from_secs(1);
const FORCED_STOP_TIME_LIMIT: Duration = Duration::from_secs(10);

enum Notice {
    Event(EventKind, Option<String>),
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

pub(crate) fn serve(
    folder: &Path,
    mount: &Path,
    access: Access,
    on_line_loss: OnLineLoss,
    addresses: &[String],
) -> Result<(), Box<dyn Error>> {
    let sources = addresses.iter().map(|address| source(address));
    let sources = sources.collect::<Result<Vec<_>, _>>()?;
    let (notices, received) = channel();
    let at_mount = |error| format!("{}: {error}", mount.display());
    prepare_mount_folder(mount).map_err(at_mount)?;
    let listener = Listener(notices.clone());
    let send_event = move |event: Event, reason: Option<&str>| {
        let reason = reason.map(str::to_string);
        let _ = listener.0.send(Notice::Event(event.kind, reason));
    };
    let engine = Arc::new(Engine::start(
        folder,
        sources,
        on_line_loss,
        Box::new(send_event),
    )?);
    listen_to_signals(notices.clone())?;
    let at_the_end = move || {
        let _ = notices.send(Notice::Unmounted);
    };
    let mounted = Mount::new(engine.clone(), mount, access, at_the_end).map_err(at_mount)?;
    let mut report = Report::new(engine.images());
    for line in report.start(mount) {
        print(&line);
    }
    engine.start_background();
    let end = wait_for_the_end(&received, &engine, &mounted, &mut report);
    let unmounted = mounted.unmount().map_err(at_mount);
    engine.stop();
    let failures = engine.images().filter_map(|image| {
        let failure = engine.failure(image.id)?;
        Some(report.failed_disk(image.id, failure))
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

fn print(line: &str) {
    let _ = writeln!(io::stdout(), "{line}");
}

fn wait_for_the_end(
    received: &Receiver<Notice>,
    engine: &Engine,
    mounted: &Mount,
    report: &mut Report,
) -> Notice {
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
                print("still in use, stops when it is free; press Ctrl+C again to stop now");
            }
        }
        match notice {
            Ok(Notice::Event(event, reason)) => print_event(event, reason, engine, report),
            Err(RecvTimeoutError::Timeout) => {}
            Ok(Notice::Signal) if is_first_signal => {}
            end => return end.unwrap_or(Notice::EngineStopped),
        }
    }
}

fn print_event(event: EventKind, reason: Option<String>, engine: &Engine, report: &mut Report) {
    let line = match event {
        EventKind::DiskFailed { image, .. } => {
            let failure = engine.failure(image);
            failure.map(|error| report.failed_disk(image, error))
        }
        event => report.line(&event, reason),
    };
    if let Some(line) = line {
        print(&line);
    }
}

fn source(address: &str) -> Result<NamedSource, String> {
    if has_password(address) {
        return Err("a password in the address is not supported, use an ssh key".to_string());
    }
    if let Some(source) = Sftp::new(address) {
        return Ok(NamedSource {
            name: source.file_name().to_string(),
            source: Box::new(source),
        });
    }
    let path = address.strip_prefix("file://").map(Path::new);
    let Some((path, name)) = path.and_then(|path| Some((path, path.file_name()?.to_str()?))) else {
        return Err(format!(
            "{address}: not an address like sftp://server/path/disk.img or file:///path/disk.img"
        ));
    };
    let source = LocalFile::new(path).map_err(|error| format!("{address}: {error}"))?;
    Ok(NamedSource {
        name: name.to_string(),
        source: Box::new(source),
    })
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
