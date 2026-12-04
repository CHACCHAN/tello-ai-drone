//! Tello との UDP の口（コマンドと応答の 8889・状態パケットの 8890）。
//!
//! 受ける所は別のタスクにし、ほかの何も待たない。送る所はソケットの写し（std）から、その場で送る
//! （緊急の送信が、非同期の実行環境の順番を待たない）。

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket as StdUdpSocket};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::protocol::{self, State};

/// 受けるバッファ（応答・状態パケットは 1 KB 未満）
const RECV_BUFFER: usize = 4096;
/// 受ける所でエラーが続く時、空回りしないための待ち
const RECV_ERROR_PAUSE: Duration = Duration::from_millis(50);

/// Tello の口と、この PC で受けるポート（試験では、空いているポートを OS に選ばせる）。
#[derive(Debug, Clone, Copy)]
pub struct Endpoints {
    /// Tello の IP とコマンドのポート（8889）
    pub tello: SocketAddrV4,
    /// 応答を受けるポート（djitellopy と同じ 8889）
    pub cmd_port: u16,
    /// 状態パケットを受けるポート（8890）
    pub state_port: u16,
    /// 映像を受けるポート（11111）
    pub video_port: u16,
}

impl Endpoints {
    /// SDK で決まったポート。
    pub fn tello(host: Ipv4Addr) -> Self {
        Self { tello: SocketAddrV4::new(host, 8889), cmd_port: 8889, state_port: 8890, video_port: 11111 }
    }
}

/// Tello に向けて送る時に、OS が選ぶこの PC の IP（Tello の Wi-Fi の口）。分からなければ 0.0.0.0（全部の口）。
///
/// UDP の connect はパケットを出さず、経路表で送り元を決めるだけ。2 つのネットワークにつないでいても、
/// Tello 側の口で送り受けする（違う口から送ると、応答が届かない）。
pub fn local_ip_for(tello: SocketAddrV4) -> Ipv4Addr {
    let probe = || -> io::Result<Ipv4Addr> {
        let socket = StdUdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        socket.connect(tello)?;
        match socket.local_addr()? {
            SocketAddr::V4(a) => Ok(*a.ip()),
            SocketAddr::V6(_) => Ok(Ipv4Addr::UNSPECIFIED),
        }
    };
    match probe() {
        Ok(ip) => ip,
        Err(e) => {
            tracing::debug!("Tello（{tello}）への経路が分かりません: {e}");
            Ipv4Addr::UNSPECIFIED
        }
    }
}

/// 開いた口。落とすと受ける所も止まる。
pub struct Link {
    /// バインドしたこの PC の IP
    pub ip: Ipv4Addr,
    pub tello: SocketAddr,
    /// 状態パケットを受けるアドレス（試験で、偽の Tello に教える）
    pub state_addr: SocketAddr,
    pub cmd_addr: SocketAddr,
    /// 送る所（受ける所と同じソケットの写し）。閉じたら None
    send: Mutex<Option<StdUdpSocket>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl Link {
    /// 8889 と 8890 を ip にバインドし、受ける所を始める。
    pub fn open(
        ip: Ipv4Addr,
        ends: &Endpoints,
        replies: mpsc::UnboundedSender<String>,
        on_state: Arc<dyn Fn(State) + Send + Sync>,
    ) -> Result<Self, String> {
        let bind = |port: u16| {
            StdUdpSocket::bind((ip, port)).map_err(|e| {
                format!("UDP {ip}:{port} を開けません（ほかの Tello のアプリが使っている、またはこの PC の IP ではありません）: {e}")
            })
        };
        let cmd = bind(ends.cmd_port)?;
        let state = bind(ends.state_port)?;
        let send = cmd.try_clone().map_err(|e| format!("UDP のソケットを写せません: {e}"))?;
        let cmd_addr = cmd.local_addr().map_err(|e| e.to_string())?;
        let state_addr = state.local_addr().map_err(|e| e.to_string())?;
        let to_tokio = |s: StdUdpSocket| -> Result<UdpSocket, String> {
            s.set_nonblocking(true).and_then(|()| UdpSocket::from_std(s)).map_err(|e| e.to_string())
        };
        let (cmd, state) = (to_tokio(cmd)?, to_tokio(state)?);
        let tello_ip = *ends.tello.ip();
        let tasks = vec![
            tokio::spawn(receive(cmd, tello_ip, "応答", move |data| {
                let text = String::from_utf8_lossy(data).trim().to_owned();
                tracing::debug!("rx {text:?}");
                let _ = replies.send(text);
            })),
            tokio::spawn(receive(state, tello_ip, "状態", move |data| {
                if let Some(s) = std::str::from_utf8(data).ok().and_then(protocol::parse_state) {
                    on_state(s);
                }
            })),
        ];
        Ok(Self {
            ip,
            tello: SocketAddr::V4(ends.tello),
            state_addr,
            cmd_addr,
            send: Mutex::new(Some(send)),
            tasks: Mutex::new(tasks),
        })
    }

    /// Tello へ 1 つ送る（待たない）。
    pub fn send(&self, text: &str) -> io::Result<()> {
        match self.send.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            Some(socket) => socket.send_to(text.as_bytes(), self.tello).map(|_| ()),
            None => Err(io::Error::new(io::ErrorKind::NotConnected, "閉じた口です")),
        }
    }

    /// 受ける所を止め、ソケットを閉じ終わるまで待つ（同じポートでバインドし直すため）。
    pub async fn close(&self) {
        let tasks = std::mem::take(&mut *self.tasks.lock().unwrap_or_else(|e| e.into_inner()));
        for task in tasks {
            task.abort();
            let _ = task.await;
        }
        self.send.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        for task in self.tasks.get_mut().unwrap_or_else(|e| e.into_inner()).iter() {
            task.abort();
        }
    }
}

/// 受け続ける。送り元が Tello でないパケットは捨てる。一時的なエラーでは止まらない
/// （止まると、映像は届くのに応答だけが届かなくなる）。
async fn receive(socket: UdpSocket, tello: Ipv4Addr, what: &'static str, on_data: impl Fn(&[u8])) {
    let mut buf = vec![0u8; RECV_BUFFER];
    let mut errors = 0u64;
    loop {
        match socket.recv_from(&mut buf).await {
            Ok((n, SocketAddr::V4(from))) if *from.ip() == tello => on_data(&buf[..n]),
            Ok((_, from)) => tracing::debug!("Tello でない所（{from}）からの{what}を捨てました"),
            // Windows: 直前の送り先が ICMP port unreachable を返しただけ。ソケットは生きている
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {}
            Err(e) => {
                errors += 1;
                // 最初の 5 回と 100 回ごとだけ出す
                if errors <= 5 || errors.is_multiple_of(100) {
                    tracing::warn!("UDP の{what}を受けられません（{errors} 回目）: {e}");
                }
                tokio::time::sleep(RECV_ERROR_PAUSE).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_loopback_address() {
        assert_eq!(local_ip_for(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 8889)), Ipv4Addr::LOCALHOST);
    }

    #[tokio::test]
    async fn sends_and_receives() {
        let fake = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let SocketAddr::V4(fake_addr) = fake.local_addr().unwrap() else { unreachable!() };
        let ends = Endpoints { tello: fake_addr, cmd_port: 0, state_port: 0, video_port: 0 };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (state_tx, mut state_rx) = mpsc::unbounded_channel();
        let link = Link::open(Ipv4Addr::LOCALHOST, &ends, tx, Arc::new(move |s| drop(state_tx.send(s)))).unwrap();
        link.send("command").unwrap();
        let mut buf = [0u8; 64];
        let (n, from) = fake.recv_from(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], b"command");
        assert_eq!(from, link.cmd_addr);
        fake.send_to(b"ok\r\n", from).await.unwrap();
        assert_eq!(rx.recv().await.unwrap(), "ok");
        fake.send_to(b"h:12;bat:50;", link.state_addr).await.unwrap();
        assert_eq!(state_rx.recv().await.unwrap().h, Some(12));
        link.close().await;
    }
}
