//! Passes on the output of an interactive command with its secret values masked.

use std::io::{self, Read, Write};

use super::OutputMasker;

/// Copy `source` to `target` until it ends, with secret values masked.
///
/// Text is passed on as soon as it can't be the start of a secret, also without a line
/// break, so that the user sees the questions of the command.
pub(crate) fn relay_masked(
    mut source: impl Read,
    mut target: impl Write,
    masker: &OutputMasker,
) -> io::Result<()> {
    let mut pending = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        let length = match source.read(&mut chunk) {
            Ok(length) => length,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        pending.extend_from_slice(&chunk[..length]);
        let has_ended = length == 0;
        let decodable = if has_ended {
            pending.len()
        } else {
            without_split_character(&pending)
        };
        let text = String::from_utf8_lossy(&pending[..decodable]).into_owned();
        let settled = if has_ended {
            text.len()
        } else {
            masker.settled_length(&text)
        };
        if settled > 0 {
            target.write_all(masker.mask(&text[..settled]).as_bytes())?;
            target.flush()?;
        }
        if has_ended {
            return Ok(());
        }
        let undecoded = pending.split_off(decodable);
        pending = text.into_bytes().split_off(settled);
        pending.extend(undecoded);
    }
}

/// Return the length of `bytes` without a character at the end that is not complete.
fn without_split_character(bytes: &[u8]) -> usize {
    (1..=bytes.len().min(3))
        .find_map(|length| {
            let start = bytes.len() - length;
            let needed = match bytes[start] {
                0xC0..=0xDF => 2,
                0xE0..=0xEF => 3,
                0xF0..=0xF7 => 4,
                0x80..=0xBF => return None,
                _ => 1,
            };
            Some(if needed > length { start } else { bytes.len() })
        })
        .unwrap_or(bytes.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};

    /// A source that gives one chunk for each read.
    struct Chunks(Vec<Vec<u8>>);

    impl Read for Chunks {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                return Ok(0);
            }
            let chunk = self.0.remove(0);
            buffer[..chunk.len()].copy_from_slice(&chunk);
            Ok(chunk.len())
        }
    }

    fn masker(secrets: &[&str]) -> OutputMasker {
        let mut masker = OutputMasker::with_mask("***");
        masker.add_secrets(secrets.iter().copied());
        masker
    }

    fn relayed(chunks: &[&[u8]], secrets: &[&str]) -> String {
        let source = Chunks(chunks.iter().map(|chunk| chunk.to_vec()).collect());
        let mut target = Vec::new();
        relay_masked(source, &mut target, &masker(secrets)).unwrap();
        String::from_utf8(target).unwrap()
    }

    #[test]
    fn secrets_are_masked_wherever_the_output_is_split() {
        let output = "a fake-token b fake-token-long c \u{e9}fake-tok";
        let secrets = ["fake-token", "fake-token-long", "long c"];
        let whole = relayed(&[output.as_bytes()], &secrets);
        assert!(!whole.contains("fake-token"), "{whole}");

        for split in 1..output.len() {
            let (first, second) = output.as_bytes().split_at(split);
            assert_eq!(relayed(&[first, second], &secrets), whole, "{split}");
        }
        let bytes: Vec<&[u8]> = output.as_bytes().chunks(1).collect();
        assert_eq!(relayed(&bytes, &secrets), whole);
    }

    #[test]
    fn output_without_secrets_is_unchanged() {
        for output in ["", "one\r\ntwo", "\u{1b}[1mbold\u{1b}[0m"] {
            assert_eq!(relayed(&[output.as_bytes()], &["fake-token"]), output);
        }
    }

    struct Shared(Arc<Mutex<Vec<u8>>>, mpsc::Sender<()>);

    impl Write for Shared {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.1.send(()).map_err(io::Error::other)
        }
    }

    struct Channel(mpsc::Receiver<Vec<u8>>);

    impl Read for Channel {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let Ok(chunk) = self.0.recv() else {
                return Ok(0);
            };
            buffer[..chunk.len()].copy_from_slice(&chunk);
            Ok(chunk.len())
        }
    }

    #[test]
    fn question_without_a_line_break_is_shown_at_once() {
        let (command, source) = mpsc::channel();
        let (flushed, was_flushed) = mpsc::channel();
        let shown = Arc::new(Mutex::new(Vec::new()));
        let target = Shared(Arc::clone(&shown), flushed);
        let relay = std::thread::spawn(move || {
            relay_masked(Channel(source), target, &masker(&["fake-token"]))
        });

        command.send(b"Continue? [y/n] ".to_vec()).unwrap();

        let timeout = std::time::Duration::from_secs(10);
        assert!(was_flushed.recv_timeout(timeout).is_ok());
        assert_eq!(*shown.lock().unwrap(), b"Continue? [y/n] ");
        drop(command);
        relay.join().unwrap().unwrap();
    }
}
