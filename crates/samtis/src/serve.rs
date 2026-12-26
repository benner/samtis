use std::error::Error;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

use samtis_core::{Event, EventKind};
use samtis_engine::{Engine, LocalFile, NamedSource};
use samtis_mount::Mount;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use crate::report::Report;

enum Notice {
    Event(Event),
    EngineStopped,
    Signal,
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
    addresses: &[String],
) -> Result<(), Box<dyn Error>> {
    let sources = addresses.iter().map(|address| source(address));
    let sources = sources.collect::<Result<Vec<_>, _>>()?;
    let (notices, received) = channel();
    let mut signals = Signals::new([SIGHUP, SIGINT, SIGTERM])?;
    let signal_notices = notices.clone();
    thread::spawn(move || {
        for _ in signals.forever() {
            let _ = signal_notices.send(Notice::Signal);
        }
    });
    let at_mount = |error| format!("{}: {error}", mount.display());
    prepare_mount_folder(mount).map_err(at_mount)?;
    let listener = Listener(notices);
    let send_event = move |event| {
        let _ = listener.0.send(Notice::Event(event));
    };
    let engine = Arc::new(Engine::start(folder, sources, Box::new(send_event))?);
    let mounted = Mount::new(engine.clone(), mount).map_err(at_mount)?;
    let mut report = Report::new(engine.images());
    for line in report.start(mount) {
        println!("{line}");
    }
    engine.start_background();
    wait_for_the_end(&received, &engine, &mut report);
    let unmounted = mounted.unmount().map_err(at_mount);
    engine.stop();
    let failures = engine.images().filter_map(|image| {
        let failure = engine.failure(image.id)?;
        Some(report.failed_disk(image.id, failure))
    });
    let failures: Vec<String> = failures.collect();
    if failures.is_empty() {
        Ok(unmounted?)
    } else {
        Err(failures.join(", ").into())
    }
}

fn wait_for_the_end(received: &Receiver<Notice>, engine: &Engine, report: &mut Report) {
    while let Ok(Notice::Event(event)) = received.recv() {
        let line = match event.kind {
            EventKind::DiskFailed { image, .. } => {
                let failure = engine.failure(image);
                failure.map(|error| report.failed_disk(image, error))
            }
            kind => report.line(&kind),
        };
        if let Some(line) = line {
            println!("{line}");
        }
    }
}

fn source(address: &str) -> Result<NamedSource, String> {
    let path = address.strip_prefix("file://").map(Path::new);
    let Some((path, name)) = path.and_then(|path| Some((path, path.file_name()?.to_str()?))) else {
        return Err(format!(
            "{address}: not an address like file:///path/disk.img"
        ));
    };
    let source = LocalFile::new(path).map_err(|error| format!("{address}: {error}"))?;
    Ok(NamedSource {
        name: name.to_string(),
        source: Box::new(source),
    })
}

fn prepare_mount_folder(mount: &Path) -> std::io::Result<()> {
    let state = fs::metadata(mount).map_err(|error| error.kind());
    if state.is_err_and(|error| error == ErrorKind::NotConnected) {
        Command::new("fusermount3").arg("-u").arg(mount).status()?;
    }
    fs::create_dir_all(mount)
}
