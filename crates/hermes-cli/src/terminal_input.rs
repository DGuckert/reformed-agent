//! One reader for the terminal's input, shared by every prompt that reads a
//! line, so a prompt that stops waiting leaves no lock held and its late
//! answer is not taken as the answer to the next prompt.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

/// How often a waiting prompt checks whether its request has ended.
const POLL: Duration = Duration::from_millis(50);

/// Shown when an earlier prompt ended whilst a line was being read for it,
/// so the line typed next is discarded rather than taken as an answer.
pub(crate) const STALE: &str =
    "\n[input] An earlier question has closed. Press Enter to clear anything typed for it.\n";

/// Reads lines on a thread of its own, one each time a prompt asks.
pub(crate) struct LineReader(Mutex<Reading>);

type Line = io::Result<String>;

struct Reading {
    want: Sender<()>,
    lines: Receiver<Line>,
    /// A line was asked for and has not been received. Between calls, it
    /// was asked for by a call that has since ended.
    pending: bool,
}

/// Fails once `ended` is set, so a prompt for a request that has ended
/// neither prints nor reads.
fn check_open(ended: &AtomicBool) -> io::Result<()> {
    if ended.load(Ordering::SeqCst) {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the request has ended",
        ));
    }
    Ok(())
}

/// Write `text` unless the request has ended.
pub(crate) fn say(output: &mut dyn Write, ended: &AtomicBool, text: &str) -> io::Result<()> {
    check_open(ended)?;
    output.write_all(text.as_bytes())?;
    output.flush()
}

impl Reading {
    /// The line asked for; an empty line means the input has ended.
    fn wait(&mut self, ended: &AtomicBool) -> io::Result<String> {
        loop {
            let received = self.lines.recv_timeout(POLL);
            if !matches!(received, Err(RecvTimeoutError::Timeout)) {
                self.pending = false;
            }
            check_open(ended)?;
            match received {
                Ok(line) => return line,
                Err(RecvTimeoutError::Disconnected) => return Ok(String::new()),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }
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

    /// Show `prompt` on `output`, then read the line typed for it; an empty
    /// line means the input has ended. A line still being read for an
    /// earlier prompt that has ended is discarded first, after saying so.
    /// Fails once `ended` is set, and then shows nothing more.
    pub(crate) fn next_line(
        &self,
        ended: &AtomicBool,
        output: &mut dyn Write,
        prompt: &str,
    ) -> io::Result<String> {
        let mut reading = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if reading.pending {
            say(output, ended, STALE)?;
            let _ = reading.wait(ended);
        }
        say(output, ended, prompt)?;
        reading.pending = reading.want.send(()).is_ok();
        reading.wait(ended)
    }
}

fn read_stdin_line() -> Line {
    let mut line = String::new();
    io::stdin().read_line(&mut line).map(|_| line)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A reader whose lines the test types, and a signal each time a line
    /// is asked for.
    pub(crate) fn typed() -> (LineReader, Sender<&'static str>, Receiver<()>) {
        let (typing, typed) = channel::<&'static str>();
        let (ask, asks) = channel();
        let reader = LineReader::spawn(move || {
            let _ = ask.send(());
            Ok(typed.recv().unwrap_or_default().to_string())
        });
        (reader, typing, asks)
    }

    /// Output that hands each write to the test as it happens.
    pub(crate) struct Shown(pub(crate) Sender<String>);

    impl Write for Shown {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let _ = self.0.send(String::from_utf8_lossy(bytes).into_owned());
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    pub(crate) const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn a_line_asked_for_by_an_ended_prompt_never_answers_a_later_one() {
        let (reader, typing, asks) = typed();
        let ended = AtomicBool::new(false);
        let (shows, shown) = channel();
        let reader = &reader;
        std::thread::scope(|scope| {
            // Owned here, so a failed check ends the input and the prompt
            // threads instead of leaving them waiting.
            let typing = typing;
            let first = scope.spawn(|| reader.next_line(&ended, &mut io::sink(), "a> "));
            asks.recv_timeout(WAIT).unwrap();
            ended.store(true, Ordering::SeqCst);
            let err = first.join().unwrap().unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut);
            let open = AtomicBool::new(false);
            let second = scope.spawn(move || reader.next_line(&open, &mut Shown(shows), "b> "));
            assert_eq!(shown.recv_timeout(WAIT).unwrap(), STALE);
            typing.send("typed for a\n").unwrap();
            assert_eq!(shown.recv_timeout(WAIT).unwrap(), "b> ");
            asks.recv_timeout(WAIT).unwrap();
            assert_eq!(
                shown.recv_timeout(POLL * 2),
                Err(RecvTimeoutError::Timeout),
                "a slow answer should leave the prompt open without repeating it"
            );
            typing.send("fresh\n").unwrap();
            assert_eq!(second.join().unwrap().unwrap(), "fresh\n");
        });
        let mut output = Vec::new();
        assert_eq!(
            reader
                .next_line(&ended, &mut output, "c> ")
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
        assert!(output.is_empty());
        assert!(
            asks.recv_timeout(POLL).is_err(),
            "an ended prompt reads nothing"
        );
        let open = AtomicBool::new(false);
        assert_eq!(reader.next_line(&open, &mut io::sink(), "").unwrap(), "");
    }

    #[test]
    fn a_reader_that_stops_reads_as_the_end_of_input() {
        let reader = LineReader::spawn(|| panic!("input gone"));
        let open = AtomicBool::new(false);
        for _ in 0..2 {
            let mut output = Vec::new();
            assert_eq!(reader.next_line(&open, &mut output, "> ").unwrap(), "");
            assert_eq!(output, b"> ", "no stale-line notice once input is gone");
        }
    }

    #[test]
    fn standard_input_has_one_shared_reader() {
        assert!(std::ptr::eq(LineReader::stdin(), LineReader::stdin()));
    }
}
