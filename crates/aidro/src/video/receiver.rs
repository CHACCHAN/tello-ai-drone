//! 映像を受けてデコードする専用のスレッド（UDP 11111）。デコードは重いので、非同期の実行環境の外で回す。

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::VideoHub;
use super::h264::{Assembler, Decoder};

/// 受信が途切れてからデコーダーを開き直すまで（次に届く流れは、頭から組み立て直す）
const READ_TIMEOUT: Duration = Duration::from_secs(2);
/// 開き直す前の待ち
const REOPEN_WAIT: Duration = Duration::from_millis(500);
/// 止める合図を見る間隔（ソケットの受ける待ちの長さ）
const POLL: Duration = Duration::from_millis(250);
/// 受けるバッファ（Tello のパケットは 1460 バイト。UDP の上限まで受けられるようにする）
const RECV_BUFFER: usize = 65536;

/// 映像を受けているスレッド。stop() で止める。
pub struct Receiver {
    pub ip: Ipv4Addr,
    #[cfg_attr(not(test), allow(dead_code, reason = "試験が送り先に使う"))]
    addr: SocketAddr,
    halt: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Receiver {
    /// bind にバインドして受け始める。送り元が source でないパケットは捨てる。
    pub fn start(bind: SocketAddrV4, source: Ipv4Addr, hub: Arc<VideoHub>) -> io::Result<Self> {
        let socket = UdpSocket::bind(bind)?;
        socket.set_read_timeout(Some(POLL))?;
        let addr = socket.local_addr()?;
        let decoder = Decoder::new().map_err(io::Error::other)?;
        let halt = Arc::new(AtomicBool::new(false));
        let thread = {
            let halt = Arc::clone(&halt);
            std::thread::Builder::new()
                .name("tello-video".into())
                .spawn(move || run(&socket, source, &hub, decoder, &halt))?
        };
        tracing::info!("映像を受け始めました（UDP {addr}）");
        Ok(Self { ip: *bind.ip(), addr, halt, thread: Some(thread) })
    }

    #[cfg(test)]
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// 止める合図を出す。返すスレッドを join すると、ソケットが閉じ終わる（最大 0.25 秒ほど）。
    pub fn stop(mut self) -> Option<JoinHandle<()>> {
        self.halt.store(true, Ordering::Relaxed);
        self.thread.take()
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.halt.store(true, Ordering::Relaxed);
    }
}

fn run(socket: &UdpSocket, source: Ipv4Addr, hub: &VideoHub, mut decoder: Decoder, halt: &AtomicBool) {
    let mut assembler = Assembler::new();
    let mut buf = vec![0u8; RECV_BUFFER];
    let mut last_data: Option<Instant> = None;
    let mut errors = 0u64;
    let mut frames = 0u64;
    while !halt.load(Ordering::Relaxed) {
        match socket.recv_from(&mut buf) {
            Ok((n, SocketAddr::V4(from))) if *from.ip() == source => {
                last_data = Some(Instant::now());
                for unit in assembler.push(&buf[..n]) {
                    match decoder.decode(&unit) {
                        Ok(Some(pic)) => {
                            frames += 1;
                            if frames == 1 {
                                tracing::info!("映像が届きました（{}×{}）", pic.width, pic.height);
                            }
                            hub.publish(pic.width, pic.height, pic.rgb);
                        }
                        Ok(None) => {}
                        // 欠けた絵は捨て、次のキーフレームから戻る
                        Err(e) => {
                            errors += 1;
                            if errors <= 5 || errors.is_multiple_of(100) {
                                tracing::debug!("映像の絵をデコードできません（{errors} 回目）: {e:#}");
                            }
                        }
                    }
                }
            }
            Ok((_, from)) => tracing::debug!("Tello でない所（{from}）からの映像を捨てました"),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                if last_data.is_some_and(|t| t.elapsed() > READ_TIMEOUT) {
                    tracing::info!(
                        "映像が {} 秒届いていません。次に届いた所から組み立て直します",
                        READ_TIMEOUT.as_secs()
                    );
                    last_data = None;
                    reopen(&mut assembler, &mut decoder);
                }
            }
            // Windows: 直前の送り先が ICMP port unreachable を返しただけ
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {}
            Err(e) => {
                tracing::warn!("映像を受けられません: {e}");
                reopen(&mut assembler, &mut decoder);
                std::thread::sleep(REOPEN_WAIT);
            }
        }
    }
    tracing::debug!("映像の受信を止めました（{frames} 枚）");
}

/// 組み立てとデコーダーを捨てて、頭から始め直す。
fn reopen(assembler: &mut Assembler, decoder: &mut Decoder) {
    assembler.reset();
    match Decoder::new() {
        Ok(d) => *decoder = d,
        Err(e) => tracing::warn!("{e:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::h264::tests::{encode, packets};
    use super::*;

    /// openh264 で作った映像を、Tello と同じに 1460 バイトずつの UDP で流し、届いた絵の大きさと色を見る。
    #[test]
    fn decodes_a_tello_like_stream() {
        let hub = VideoHub::new();
        let rx =
            Receiver::start(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0), Ipv4Addr::LOCALHOST, Arc::clone(&hub)).unwrap();
        let tello = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let units = encode(960, 720, [30, 60, 220], 5);
        assert!(units[0].len() > 1460, "I フレームは何パケットかに分かれる");
        for unit in &units {
            for p in packets(unit) {
                tello.send_to(p, rx.local_addr()).unwrap();
                // UDP の受ける所があふれないよう、少し間をあける（Tello も 1 枚ずつ流す）
                std::thread::sleep(Duration::from_micros(200));
            }
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while hub.latest().is_none_or(|f| f.seq < 5) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let frame = hub.latest().expect("絵が 1 枚も届きません");
        assert_eq!(frame.seq, 5);
        assert_eq!((frame.width, frame.height, frame.rgb.len()), (960, 720, 960 * 720 * 3));
        let mean = |c: usize| frame.rgb.iter().skip(c).step_by(3).map(|&v| f64::from(v)).sum::<f64>() / (960.0 * 720.0);
        let (r, g, b) = (mean(0), mean(1), mean(2));
        assert!((r - 30.0).abs() < 12.0 && (g - 60.0).abs() < 12.0 && (b - 220.0).abs() < 12.0, "{r} {g} {b}");
        if let Some(t) = rx.stop() {
            t.join().unwrap();
        }
    }

    #[test]
    fn ignores_others() {
        let hub = VideoHub::new();
        // 送り元を 127.0.0.1 以外にして、届いた物を捨てるか見る
        let rx =
            Receiver::start(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0), Ipv4Addr::new(192, 0, 2, 1), Arc::clone(&hub))
                .unwrap();
        let other = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        for unit in encode(64, 64, [0, 0, 0], 2) {
            other.send_to(&unit, rx.local_addr()).unwrap();
        }
        std::thread::sleep(Duration::from_millis(300));
        assert!(hub.latest().is_none());
        drop(rx);
    }
}
