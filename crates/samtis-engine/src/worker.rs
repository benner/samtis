use std::io;
use std::sync::mpsc::{Sender, channel};
use std::thread::{self, JoinHandle};

use crate::message::Message;

pub(crate) fn start<Task: Send + 'static>(
    messages: Sender<Message>,
    mut work: impl FnMut(Task) -> io::Result<Message> + Send + 'static,
) -> (Sender<Task>, JoinHandle<()>) {
    let (tasks, waiting) = channel();
    let thread = thread::spawn(move || {
        for task in waiting {
            let result = work(task);
            let has_failed = result.is_err();
            let _ = messages.send(result.unwrap_or_else(Message::DiskFailed));
            if has_failed {
                return;
            }
        }
    });
    (tasks, thread)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_reports_an_error_and_does_nothing_afterwards() {
        let (messages, received) = channel();
        let (tasks, thread) = start(messages, |is_good: bool| {
            let error = || io::Error::other("the disk is full");
            is_good.then_some(Message::Stop).ok_or_else(error)
        });
        for is_good in [true, false, true] {
            let _ = tasks.send(is_good);
        }
        drop(tasks);
        thread.join().unwrap();

        let received: Vec<Message> = received.iter().collect();
        assert!(matches!(
            received[..],
            [Message::Stop, Message::DiskFailed(_)]
        ));
    }
}
