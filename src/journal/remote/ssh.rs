use std::io::{BufReader, BufWriter};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Duration;

use anyhow::{Context, Result, ensure};

use super::protocol::{COMMAND, Reply, Request, Transport, read, write};

pub(super) fn validate_host(host: &str) -> Result<()> {
    ensure!(
        (1..=253).contains(&host.len())
            && host.as_bytes()[0].is_ascii_alphanumeric()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
        "use a configured SSH host alias, not a URL, command or password"
    );
    Ok(())
}

pub(super) struct Ssh {
    child: Child,
    send: SyncSender<Request>,
    receive: Receiver<Reply>,
}

impl Ssh {
    pub(super) fn open(host: &str) -> Result<Self> {
        validate_host(host)?;
        // Use the system client and the operator's key/agent. Never append
        // request fields to the remote command, or prompt in a GUI/hook.
        let mut ssh = crate::host::command("/usr/bin/ssh")?;
        if let Some(config) = std::env::var_os("TRUSTICANUM_SSH_CONFIG") {
            let path = PathBuf::from(config);
            ensure!(
                path.is_absolute() && path.is_file(),
                "expected an absolute SSH config file"
            );
            ssh.arg("-F").arg(path);
        }
        let mut child = ssh
            .args([
                "-T",
                "-oBatchMode=yes",
                "-oStrictHostKeyChecking=yes",
                "-oClearAllForwardings=yes",
                "-oForwardAgent=no",
                "-oForwardX11=no",
                "-oConnectTimeout=6",
                "-oServerAliveInterval=10",
                "-oServerAliveCountMax=2",
                "-oControlPath=none",
                "-oPermitLocalCommand=no",
                "-oUpdateHostKeys=no",
                "--",
                host,
                COMMAND,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("start the system OpenSSH client")?;
        let mut input = BufReader::new(child.stdout.take().context("SSH stdout")?);
        let mut output = BufWriter::new(child.stdin.take().context("SSH stdin")?);
        let (send, requests) = mpsc::sync_channel::<Request>(1);
        let (replies, receive) = mpsc::sync_channel::<Reply>(1);
        // Alive SSH sessions can still have an unresponsive receiver. Bound
        // the complete pipe exchange (write *and* read) without holding a DB lock.
        std::thread::spawn(move || {
            while let Ok(request) = requests.recv() {
                if write(&mut output, &request).is_err() {
                    break;
                }
                let Ok(Some(reply)) = read(&mut input) else {
                    break;
                };
                if replies.send(reply).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            send,
            receive,
        })
    }
}

impl Transport for Ssh {
    fn exchange(&mut self, request: Request) -> Result<Reply> {
        self.send
            .send(request)
            .ok()
            .context("SSH connection closed")?;
        let reply = self
            .receive
            .recv_timeout(Duration::from_secs(60))
            .context("SSH sync interrupted; check host key, device key and server access")?;
        ensure!(
            !matches!(reply, Reply::Refused),
            "server refused the request; check workspace, grant or history"
        );
        Ok(reply)
    }
}

impl Drop for Ssh {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
