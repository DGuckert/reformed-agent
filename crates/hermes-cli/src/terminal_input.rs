//! One reader for the terminal's input, shared by every prompt that reads a
//! line, so a prompt that stops waiting leaves no lock held and its late
//! answer is not taken as the answer to the next prompt.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// How often a waiting prompt checks whether its request has ended.
const POLL: Duration = Duration::from_millis(50);

/// Reads lines on a thread of its own, one each time a prompt asks.
pub(crate) struct LineReader(Mutex<Reading>);

/// A line and when it was finished.
type Line = (Instant, io::Result<String>);

struct Reading {
    want: Sender<()>,
    lines: Receiver<Line>,
    /// The thread is reading a line that no prompt has received yet.
    pending: bool,
}

/// Fails once `ended` is set, so a prompt for a request that has ended
/// neither prints nor reads.
pub(crate) fn check_open(ended: &AtomicBool) -> io::Result<()> {
    if ended.load(Ordering::SeqCst) {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the request has ended",
        ));
    }
    Ok(())
}

impl LineReader {
    pub(crate) fn spawn(mut read_line: impl FnMut() -> Line + Send + 'static) -> Self {
        let (want, wanted) = channel();
        let (send, lines) = channel();
        std::thread::spawn(move || {
            for () in wanted {
                let _ = send.send(read_line());
            }
        });
        Self(Mutex::new(Reading {
            want,
            lines,
            pending: false,
        }))
    }

    /// The process's standard input. The thread is never joined, so a read
    /// still waiting does not keep the process from exiting.
    pub(crate) fn stdin() -> &'static Self {
        static STDIN: OnceLock<LineReader> = OnceLock::new();
        STDIN.get_or_init(|| Self::spawn(read_stdin_line))
    }

    /// The next line finished after this call; an empty line means the
    /// input has ended. Fails once `ended` is set.
    pub(crate) fn next_line(&self, ended: &AtomicBool) -> io::Result<String> {
        let since = Instant::now();
        let mut reading = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if !reading.pending {
                reading.pending = reading.want.send(()).is_ok();
            }
            let received = reading.lines.recv_timeout(POLL);
            if received.is_ok() {
                reading.pending = false;
            }
            check_open(ended)?;
            match received {
                Ok((at, line)) if at >= since => return line,
                Err(RecvTimeoutError::Disconnected) => return Ok(String::new()),
                _ => {}
            }
        }
    }
}

fn read_stdin_line() -> Line {
    let mut line = String::new();
    let read = io::stdin().read_line(&mut line).map(|_| line);
    (Instant::now(), read)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader whose lines the test types, and a signal for each line read.
    fn typed() -> (LineReader, Sender<&'static str>, Receiver<()>) {
        let (typing, typed) = channel::<&'static str>();
        let (read, reads) = channel();
        let reader = LineReader::spawn(move || {
            let text = typed.recv().unwrap_or_default();
            let at = Instant::now();
            let _ = read.send(());
            (at, Ok(text.to_string()))
        });
        (reader, typing, reads)
    }

    #[test]
    fn a_line_typed_after_its_prompt_ended_is_not_the_next_answer() {
        let (reader, typing, reads) = typed();
        let ended = AtomicBool::new(false);
        typing.send("first\n").unwrap();
        assert_eq!(reader.next_line(&ended).unwrap(), "first\n");
        ended.store(true, Ordering::SeqCst);
        let err = reader.next_line(&ended).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(check_open(&ended).is_err());
        typing.send("late\n").unwrap();
        reads.recv().unwrap();
        reads.recv().unwrap();
        typing.send("fresh\n").unwrap();
        let open = AtomicBool::new(false);
        assert_eq!(reader.next_line(&open).unwrap(), "fresh\n");
        drop(typing);
        assert_eq!(reader.next_line(&open).unwrap(), "");
    }

    #[test]
    fn a_reader_that_stops_reads_as_the_end_of_input() {
        let reader = LineReader::spawn(|| panic!("input gone"));
        assert_eq!(reader.next_line(&AtomicBool::new(false)).unwrap(), "");
        assert_eq!(reader.next_line(&AtomicBool::new(false)).unwrap(), "");
    }

    #[test]
    fn standard_input_has_one_shared_reader() {
        assert!(std::ptr::eq(LineReader::stdin(), LineReader::stdin()));
    }
}
