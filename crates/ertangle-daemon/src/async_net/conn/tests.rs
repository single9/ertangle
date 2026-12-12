use tokio::net::TcpListener;

use super::*;
use crate::noise::derive_psk;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Ordering rule "control before data": frames waiting on the control queue are sealed ahead
/// of data that was queued first, so credit and heartbeats never wait behind a full stream.
#[tokio::test]
async fn control_frames_overtake_queued_data() -> TestResult {
    let (a, b) = (StaticKey::generate()?, Arc::new(StaticKey::generate()?));
    let psk = derive_psk("t")?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let auth = LinkAuth {
        local: Arc::new(a),
        remote_public: *b.public(),
        psk: psk.clone(),
    };
    let t = Timing::default();
    let addr = listener.local_addr()?;
    let server = async {
        let (tcp, _) = listener.accept().await?;
        respond(tcp.into_std()?, &b, |_| Ok((psk.clone(), ())), &t).await
    };
    let (client, server) = tokio::join!(dial(addr, &auth, &t), server);
    let (client, (server, ())) = (client?, server?);

    let (ctl_tx, ctl_rx) = tmpsc::unbounded_channel();
    let (data_tx, data_rx) = tmpsc::channel(8);
    let data = Frame::data_frame(1, b"data");
    let ping = Frame::Ping(7).encode();
    data_tx.send(data.clone()).await?;
    data_tx.send(data.clone()).await?;
    ctl_tx.send(ping.clone())?;
    let (_rd, wr) = client.tcp.into_split();
    let writer = tokio::spawn(writer_task(
        wr,
        Sealer::new(client.transport),
        ctl_rx,
        data_rx,
        t.write,
    ));
    let (rd, _wr) = server.tcp.into_split();
    let mut src = RecordSource::new(rd, server.transport);
    for want in [&ping, &data, &data] {
        let n = timeout(Duration::from_secs(5), src.next()).await??;
        assert_eq!(src.plain(n), want.as_slice());
    }
    writer.abort();
    Ok(())
}
