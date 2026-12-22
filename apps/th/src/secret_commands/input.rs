//! Read values only from a private terminal or an explicitly selected byte stream.
use crate::{Error, Result, runtime::prompt};
use rustix::termios::{self, OptionalActions, Termios};
use std::{
    fs::{File, OpenOptions},
    io::{self, IsTerminal, Read, Write},
};
use th_secrets::MAX_VALUE_BYTES;
use zeroize::Zeroizing;

pub(super) fn terminal(interactive: bool) -> Result<File> {
    let private = || {
        Error::input(
            "PRIVATE_TERMINAL_REQUIRED",
            "Use a private, unrecorded terminal.",
        )
    };
    if !interactive {
        return Err(private());
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|_| private())
}

fn cancelled() -> Error {
    Error::input("CANCELLED", "Cancelled. Nothing changed.")
}

pub(super) fn confirm(question: &str) -> Result<()> {
    match prompt(&format!("{question} [y/N]"))?.as_str() {
        "y" | "Y" | "yes" => Ok(()),
        _ => Err(cancelled()),
    }
}

fn invalid() -> Error {
    Error::input(
        "INVALID_SECRET_VALUE",
        format!("Use UTF-8 without NUL, up to {MAX_VALUE_BYTES} bytes."),
    )
}

pub(super) fn validate(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes)
        .ok()
        .filter(|v| th_secrets::valid_value(v))
        .ok_or_else(invalid)
}

pub(super) fn pipe() -> Result<Zeroizing<Vec<u8>>> {
    let stream = io::stdin();
    if stream.is_terminal() {
        return Err(Error::input(
            "PIPE_REQUIRED",
            "Use a pipe or file with --stdin. For hidden entry, omit --stdin and --apply.",
        ));
    }
    read_stream(stream.lock())
}

fn read_stream(stream: impl Read) -> Result<Zeroizing<Vec<u8>>> {
    let limit = MAX_VALUE_BYTES + 1;
    let mut bytes = Zeroizing::new(Vec::with_capacity(limit));
    stream.take(limit as u64).read_to_end(&mut bytes)?;
    validate(&bytes)?;
    Ok(bytes)
}

struct Restore<'a>(&'a File, Termios);

impl Drop for Restore<'_> {
    fn drop(&mut self) {
        let _ = termios::tcsetattr(self.0, OptionalActions::Flush, &self.1);
    }
}

// Raw input avoids truncation at the terminal's canonical line limit. Handle
// Ctrl-C as input so that cancellation also restores the terminal settings.
pub(super) fn hidden(mut tty: &File, name: &str) -> Result<Zeroizing<Vec<u8>>> {
    let previous = termios::tcgetattr(tty).map_err(io::Error::from)?;
    let mut hidden = previous.clone();
    hidden.make_raw();
    termios::tcsetattr(tty, OptionalActions::Flush, &hidden).map_err(io::Error::from)?;
    let restore = Restore(tty, previous);
    write!(tty, "Value for {name} (hidden, Enter to finish): ")?;
    tty.flush()?;
    let result = read_line(tty);
    drop(restore);
    writeln!(tty)?;
    result
}

fn read_line(mut reader: impl Read) -> Result<Zeroizing<Vec<u8>>> {
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_VALUE_BYTES));
    let mut byte = Zeroizing::new([0u8]);
    loop {
        reader.read_exact(&mut *byte).map_err(|_| cancelled())?;
        match byte[0] {
            b'\n' | b'\r' => break,
            3 | 4 | 26 | 28 => return Err(cancelled()),
            8 | 127 => {
                // Backspace removes the preceding UTF-8 character.
                while bytes.pop().is_some_and(|b: u8| b & 0xc0 == 0x80) {}
            }
            21 => bytes.clear(),
            0 => return Err(invalid()),
            b if bytes.len() < MAX_VALUE_BYTES => bytes.push(b),
            _ => return Err(invalid()),
        }
    }
    validate(&bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_preserves_text_but_terminal_consumes_the_submit_key() {
        let sample = "  '雪'=$HOME \"😀\"  \n";
        let bytes = read_stream(sample.as_bytes()).unwrap();
        assert_eq!(*bytes, sample.as_bytes());
        assert_eq!(
            *read_line(sample.as_bytes()).unwrap(),
            sample.trim_end_matches('\n').as_bytes()
        );
        assert_eq!(*read_line("雪\u{7f}a\r".as_bytes()).unwrap(), b"a");
        assert!(read_stream(&b""[..]).unwrap().is_empty());
        assert!(read_line(&b"\n"[..]).unwrap().is_empty());
        assert_eq!(
            read_line(&b"partial\x03"[..]).unwrap_err().code,
            "CANCELLED"
        );
        assert_eq!(read_line(&b"partial"[..]).unwrap_err().code, "CANCELLED");
    }

    #[test]
    fn input_limits_are_checked_before_a_write() {
        assert!(read_stream(vec![b'x'; MAX_VALUE_BYTES].as_slice()).is_ok());
        let oversized = vec![b'x'; MAX_VALUE_BYTES + 1];
        for invalid in [&b"a\0"[..], &b"\xff"[..], oversized.as_slice()] {
            assert_eq!(
                read_stream(invalid).unwrap_err().code,
                "INVALID_SECRET_VALUE"
            );
        }
    }
}
