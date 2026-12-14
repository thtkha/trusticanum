use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::thread;

use anyhow::{Context, Result, bail};

pub(super) struct Execution {
    pub stdout: Stream,
    pub stderr: Stream,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub spawn_error: Option<String>,
}

#[derive(Default)]
pub(super) struct Stream {
    pub text: String,
    pub bytes: u64,
    pub truncated: bool,
    pub non_utf8: bool,
}

pub(super) fn execute(argv: &[String], limit: usize) -> Result<Execution> {
    let (program, args) = argv.split_first().context("No command was provided")?;
    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            let kind = match error.kind() {
                io::ErrorKind::NotFound => "not_found",
                io::ErrorKind::PermissionDenied => "permission_denied",
                io::ErrorKind::InvalidInput => "invalid_input",
                io::ErrorKind::WouldBlock => "would_block",
                _ => "other",
            };
            return Ok(Execution {
                stdout: Stream::default(),
                stderr: Stream::default(),
                exit_code: None,
                signal: None,
                spawn_error: Some(kind.into()),
            });
        }
    };
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");

    thread::scope(|scope| {
        let out = thread::Builder::new()
            .spawn_scoped(scope, move || drain(stdout, io::stdout().lock(), limit));
        let err = thread::Builder::new()
            .spawn_scoped(scope, move || drain(stderr, io::stderr().lock(), limit));
        let (Ok(out), Ok(err)) = (out, err) else {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Could not start command output capture");
        };
        let status = child.wait().context("Could not wait for command")?;
        let stdout = out
            .join()
            .map_err(|_| anyhow::anyhow!("Command stdout reader stopped unexpectedly"))??;
        let stderr = err
            .join()
            .map_err(|_| anyhow::anyhow!("Command stderr reader stopped unexpectedly"))??;

        #[cfg(unix)]
        let signal = {
            use std::os::unix::process::ExitStatusExt;
            status.signal()
        };
        #[cfg(not(unix))]
        let signal = None;

        Ok(Execution {
            stdout,
            stderr,
            exit_code: status.code(),
            signal,
            spawn_error: None,
        })
    })
}

fn drain(mut source: impl Read, mut sink: impl Write, limit: usize) -> Result<Stream> {
    let mut result = Stream::default();
    let mut capture = VecDeque::new();
    let mut chunk = [0; 8192];
    let mut tail = 0;
    let mut forwarding = true;

    loop {
        let n = match source.read(&mut chunk[tail..]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => bail!("Could not read command output"),
        };
        let end = tail + n;
        let bytes = &chunk[tail..end];
        result.bytes = result.bytes.saturating_add(n as u64);
        // Downstream readers can close early (e.g. `| head`). Stop forwarding
        // to that destination but keep draining the child for the journal.
        if forwarding {
            forwarding = sink.write_all(bytes).and_then(|_| sink.flush()).is_ok();
        }
        result.truncated = result.bytes > limit as u64;
        if !result.non_utf8 {
            // CI diagnostics are usually at the end of a long build. Keep a
            // bounded rolling window and never cut a UTF-8 character in half.
            let keep = &bytes[bytes.len().saturating_sub(limit)..];
            let drop = (capture.len() + keep.len()).saturating_sub(limit);
            capture.drain(..drop);
            capture.extend(keep.iter().copied());
        }

        // Validate the entire stream even after it passes the capture limit.
        // Carry only an incomplete UTF-8 suffix into the next read.
        tail = 0;
        if !result.non_utf8
            && let Err(error) = std::str::from_utf8(&chunk[..end])
        {
            if error.error_len().is_some() {
                result.non_utf8 = true;
            } else {
                tail = end - error.valid_up_to();
                chunk.copy_within(error.valid_up_to()..end, 0);
            }
        }
    }

    result.non_utf8 |= tail != 0;
    if !result.non_utf8 {
        while capture.front().is_some_and(|byte| byte & 0xc0 == 0x80) {
            capture.pop_front();
        }
        result.text = String::from_utf8(capture.into()).expect("stream was validated as UTF-8");
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SingleByte<'a>(&'a [u8]);

    impl Read for SingleByte<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let Some((first, rest)) = self.0.split_first() else {
                return Ok(0);
            };
            buf[0] = *first;
            self.0 = rest;
            Ok(1)
        }
    }

    #[test]
    fn exact_text_and_forwarded_bytes_survive_utf8_split_across_reads() {
        let input = "lead ☀\r\n中\n";
        let mut output = Vec::new();
        let stream = drain(SingleByte(input.as_bytes()), &mut output, input.len()).unwrap();

        assert_eq!(stream.text, input);
        assert_eq!(stream.bytes, input.len() as u64);
        assert!(!stream.truncated);
        assert!(!stream.non_utf8);
        assert_eq!(output, input.as_bytes());
    }

    #[test]
    fn rolling_window_keeps_complete_codepoints_and_the_last_diagnostic() {
        for (text, limit, tail) in [("abcde", 4, "bcde"), ("☀abc", 4, "abc"), ("a☀b", 4, "☀b")]
        {
            let out = drain(SingleByte(text.as_bytes()), io::sink(), limit).unwrap();
            assert!(out.truncated);
            assert_eq!(out.text, tail);
            assert_eq!(
                drain(text.as_bytes(), io::sink(), limit).unwrap().text,
                tail
            );
        }
    }

    #[test]
    fn invalid_utf8_is_forwarded_but_not_kept() {
        for (input, limit, truncated, non_utf8) in [
            (&b"abc\xf0"[..], 4, false, true),
            (&b"abc\xff"[..], 2, true, true),
            (&b"\xffabc"[..], 2, true, true),
            (&b""[..], 0, false, false),
            (&b"a"[..], 0, true, false),
        ] {
            let mut output = Vec::new();
            let stream = drain(SingleByte(input), &mut output, limit).unwrap();

            assert!(stream.text.is_empty());
            assert_eq!(stream.bytes, input.len() as u64);
            assert_eq!(stream.truncated, truncated);
            assert_eq!(stream.non_utf8, non_utf8);
            assert_eq!(output, input);
        }
    }

    #[test]
    fn broken_destination_does_not_interrupt_capture() {
        struct BrokenPipe(usize);

        impl Write for BrokenPipe {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                self.0 += 1;
                Err(io::ErrorKind::BrokenPipe.into())
            }

            fn flush(&mut self) -> io::Result<()> {
                panic!("nothing was written")
            }
        }

        let mut destination = BrokenPipe(0);
        let stream = drain(SingleByte(b"finished"), &mut destination, 100).unwrap();
        assert_eq!(stream.text, "finished");
        assert_eq!(destination.0, 1);
    }

    #[test]
    fn spawn_error_does_not_echo_arguments() {
        let run = execute(
            &[
                String::from("nonexistent\0program"),
                String::from("not for the journal"),
            ],
            32,
        )
        .unwrap();
        assert_eq!(run.spawn_error.as_deref(), Some("invalid_input"));
        assert_eq!(run.exit_code, None);
        assert_eq!(run.signal, None);
        assert_eq!(run.stdout.bytes, 0);
        assert_eq!(run.stderr.bytes, 0);
    }

    #[cfg(unix)]
    #[test]
    fn exit_failure_and_signal_are_distinct() {
        let run =
            |script: &str| execute(&["/bin/sh".into(), "-c".into(), script.into()], 32).unwrap();
        let failed = run("exit 7");
        assert_eq!(failed.exit_code, Some(7));
        assert_eq!(failed.signal, None);
        assert_eq!(failed.spawn_error, None);

        let interrupted = run("kill -TERM $$");
        assert_eq!(interrupted.exit_code, None);
        assert_eq!(interrupted.signal, Some(15));
        assert_eq!(interrupted.spawn_error, None);
    }
}
