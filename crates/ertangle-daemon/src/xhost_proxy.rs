//! Client streams: viewing a paired host through the local daemon, over the host link to it.

use super::*;
use crate::xhost_link::{unreachable_host, CLIENT_WRITE_TIMEOUT};
use crate::xhost_noise::Session;
use std::io::{Read, Write};
use tr::tr;

impl Shared {
    /// A new client connection to the paired host `host`, over whichever link reaches it.
    pub(crate) fn open_client_stream(self: &Arc<Self>, host: &str) -> Result<ConnStream, String> {
        let cfg = self.xhost_config();
        let Some(remote) = cfg.hosts.get(host).filter(|r| r.enabled) else {
            return Err(unreachable_host(host, &tr!("沒有這台已啟用的主機")));
        };
        self.host_link(host, remote).open_client()
    }

    /// Prepares and audits the serving side of a client stream; `direction` says which of the
    /// two ends dialed the link.
    pub(crate) fn open_as_client_stream(
        &self,
        stream: &ConnStream,
        session: Option<&Session>,
        direction: &str,
    ) -> std::io::Result<()> {
        // A viewer that stalls briefly (terminal resize, suspend) must not be cut off.
        stream.set_write_timeout(Some(CLIENT_WRITE_TIMEOUT))?;
        let host = match session.map(|s| &s.identity) {
            Some(crate::xhost_noise::Identity::Peer(host)) => host.as_str(),
            _ => "",
        };
        self.audit_transport_op("client_stream", "ok", host, direction);
        Ok(())
    }
}

/// Copies bytes both ways between a local client and `remote` until either side ends.
/// `pending` is what the client sent past its proxy request.
pub(crate) fn pipe(
    local: ConnStream,
    pending: &[u8],
    remote: ConnStream,
    host: &str,
) -> std::io::Result<()> {
    local.set_write_timeout(Some(CLIENT_WRITE_TIMEOUT))?;
    let mut up_from = local.try_clone()?;
    let mut up_to = remote.try_clone()?;
    up_to.write_all(pending)?;
    let up_close = local.try_clone()?;
    let up = std::thread::Builder::new()
        .name("xhost-proxy".into())
        .spawn(move || {
            // Either end failing ends the pipe; the other direction reports why.
            let _ = std::io::copy(&mut up_from, &mut up_to);
            up_to.shutdown();
        })?;
    download(remote, local, host);
    up_close.shutdown();
    if up.join().is_err() {
        tracing::warn!("主機代理執行緒異常結束");
    }
    Ok(())
}

/// The remote-to-local half; a lost link is reported to the client as an error frame.
fn download(mut remote: ConnStream, mut local: ConnStream, host: &str) {
    let mut buf = vec![0; 64 * 1024];
    // An error line may only be added between two lines.
    let mut at_boundary = true;
    loop {
        match remote.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let chunk = buf.get(..n).unwrap_or_default();
                at_boundary = chunk.ends_with(b"\n");
                if local.write_all(chunk).is_err() {
                    break;
                }
            }
            Err(_) => {
                let lost = Frame::error(tr!("與主機「{h}」的連結已中斷", h = host));
                if let (true, Ok(line)) = (at_boundary, encode_line(&lost)) {
                    // The client may be gone too.
                    let _ = local.write_all(line.as_bytes());
                }
                break;
            }
        }
    }
    remote.shutdown();
}
