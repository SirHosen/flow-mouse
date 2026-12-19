use crate::config::Edge;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

pub const PROTOCOL_MAGIC: &[u8; 4] = b"LFLW";
pub const PROBE_MAGIC: &[u8; 4] = b"LFPB";
pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_FRAME_LEN: usize = 20 * 1024 * 1024; // 20 MiB max (for large clipboard PNGs)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum StreamKind {
    Input = 1,
    Clipboard = 2,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeerInfo {
    pub instance_id: String,
    pub hostname: String,
    pub os: String,
    pub listen_port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ClientHello {
    version: u16,
    stream_kind: StreamKind,
    client_nonce: [u8; 16],
    peer_info: PeerInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ServerHello {
    version: u16,
    server_nonce: [u8; 16],
    peer_info: PeerInfo,
    server_tag: [u8; 32],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ClientAuth {
    client_tag: [u8; 32],
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum WireMessage {
    Ping(u64),
    Pong(u64),
    Enter { edge: Edge, pos: f32 },
    Leave { pos: f32 },
    MouseMove { dx: f64, dy: f64 },
    MouseButton { button: u32, pressed: bool },
    MouseScroll { dx: f64, dy: f64 },
    Key { evdev: u32, pressed: bool },
    ReleaseAll,
    ClipboardText(String),
    ClipboardPng(Vec<u8>),
    /// Announces which edge the sender placed the receiver on, so the receiver
    /// automatically activates the opposite edge for zero-config 2-way flow.
    LinkEdge { my_edge: Edge },
    /// Keyboard event forwarded in Split Keyboard mode (when keyboard and mouse are
    /// attached to different PCs and keyboard follows the active cursor screen).
    SplitKey { evdev: u32, pressed: bool },
}

fn compute_auth_tag(label: &[u8], secret: &str, a: &[u8; 16], b: &[u8; 16]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(label);
    h.update(secret.as_bytes());
    h.update(a);
    h.update(b);
    h.finalize().into()
}

fn derive_session_key(secret: &str, client_nonce: &[u8; 16], server_nonce: &[u8; 16]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"LFLW-SESSION-KEY-V1");
    h.update(secret.as_bytes());
    h.update(client_nonce);
    h.update(server_nonce);
    h.finalize().into()
}

fn make_nonce(direction: u8, counter: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[0] = direction;
    nonce[4..12].copy_from_slice(&counter.to_be_bytes());
    nonce
}

async fn write_plain_frame<W: AsyncWrite + Unpin>(writer: &mut W, payload: &[u8]) -> io::Result<()> {
    if payload.len() > 64 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "handshake frame too large",
        ));
    }
    writer.write_all(&(payload.len() as u32).to_be_bytes()).await?;
    writer.write_all(payload).await?;
    writer.flush().await
}

async fn read_plain_frame<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > 64 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid handshake frame length: {len}"),
        ));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Ok(buf)
}

pub struct EncryptedReader<R> {
    inner: BufReader<R>,
    cipher: Aes256Gcm,
    direction: u8,
    counter: u64,
    read_buf: Vec<u8>,
}

pub struct EncryptedWriter<W> {
    inner: W,
    cipher: Aes256Gcm,
    direction: u8,
    counter: u64,
    plain_buf: Vec<u8>,
    frame_buf: Vec<u8>,
}

const SCRATCH_SHRINK_THRESHOLD: usize = 64 * 1024;

impl<R: AsyncRead + Unpin> EncryptedReader<R> {
    fn new(inner: R, cipher: Aes256Gcm, direction: u8) -> Self {
        Self {
            inner: BufReader::with_capacity(8192, inner),
            cipher,
            direction,
            counter: 0,
            read_buf: Vec::with_capacity(256),
        }
    }

    pub async fn recv(&mut self) -> io::Result<WireMessage> {
        let mut len_buf = [0u8; 4];
        self.inner.read_exact(&mut len_buf).await?;
        let len = u32::from_be_bytes(len_buf) as usize;
        if len < 16 || len > MAX_FRAME_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid encrypted frame length: {len}"),
            ));
        }
        self.read_buf.resize(len, 0);
        self.inner.read_exact(&mut self.read_buf).await?;

        let nonce_bytes = make_nonce(self.direction, self.counter);
        self.counter = self.counter.wrapping_add(1);
        let plaintext = self
            .cipher
            .decrypt(Nonce::from_slice(&nonce_bytes), self.read_buf.as_slice())
            .map_err(|_| io::Error::new(io::ErrorKind::PermissionDenied, "AEAD decrypt failed"))?;

        // Reclaim large buffer memory right after big clipboard PNG transfers.
        if self.read_buf.capacity() > SCRATCH_SHRINK_THRESHOLD {
            self.read_buf = Vec::with_capacity(256);
        }

        bincode::deserialize(&plaintext)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

impl<W: AsyncWrite + Unpin> EncryptedWriter<W> {
    fn new(inner: W, cipher: Aes256Gcm, direction: u8) -> Self {
        Self {
            inner,
            cipher,
            direction,
            counter: 0,
            plain_buf: Vec::with_capacity(128),
            frame_buf: Vec::with_capacity(256),
        }
    }

    pub async fn send(&mut self, msg: &WireMessage) -> io::Result<()> {
        self.plain_buf.clear();
        bincode::serialize_into(&mut self.plain_buf, msg)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let nonce_bytes = make_nonce(self.direction, self.counter);
        self.counter = self.counter.wrapping_add(1);
        let ciphertext = self
            .cipher
            .encrypt(Nonce::from_slice(&nonce_bytes), self.plain_buf.as_slice())
            .map_err(|_| io::Error::new(io::ErrorKind::Other, "AEAD encrypt failed"))?;

        if ciphertext.len() > MAX_FRAME_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "frame exceeds MAX_FRAME_LEN",
            ));
        }
        // Pack [4-byte length][ciphertext] into one contiguous buffer so TCP_NODELAY sends
        // a single Wi-Fi packet per message instead of two fragmented packets.
        self.frame_buf.clear();
        self.frame_buf.reserve(4 + ciphertext.len());
        self.frame_buf
            .extend_from_slice(&(ciphertext.len() as u32).to_be_bytes());
        self.frame_buf.extend_from_slice(&ciphertext);

        let res = self.inner.write_all(&self.frame_buf).await;
        if self.plain_buf.capacity() > SCRATCH_SHRINK_THRESHOLD {
            self.plain_buf = Vec::with_capacity(128);
        }
        if self.frame_buf.capacity() > SCRATCH_SHRINK_THRESHOLD {
            self.frame_buf = Vec::with_capacity(256);
        }
        res?;
        self.inner.flush().await
    }
}

pub async fn client_handshake<S>(
    mut stream: S,
    stream_kind: StreamKind,
    secret: &str,
    local_info: PeerInfo,
) -> io::Result<(
    PeerInfo,
    EncryptedReader<tokio::io::ReadHalf<S>>,
    EncryptedWriter<tokio::io::WriteHalf<S>>,
)>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut client_nonce = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut client_nonce);

    stream.write_all(PROTOCOL_MAGIC).await?;
    let hello = ClientHello {
        version: PROTOCOL_VERSION,
        stream_kind,
        client_nonce,
        peer_info: local_info,
    };
    let hello_bytes =
        bincode::serialize(&hello).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write_plain_frame(&mut stream, &hello_bytes).await?;

    let mut magic = [0u8; 4];
    stream.read_exact(&mut magic).await?;
    if &magic != PROTOCOL_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid server protocol magic",
        ));
    }
    let srv_bytes = read_plain_frame(&mut stream).await?;
    let srv: ServerHello = bincode::deserialize(&srv_bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    if srv.version != PROTOCOL_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("protocol version mismatch: server={}", srv.version),
        ));
    }

    let expected_srv_tag =
        compute_auth_tag(b"LFLW-SRV", secret, &client_nonce, &srv.server_nonce);
    if expected_srv_tag != srv.server_tag {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "pairing key mismatch (server auth failed)",
        ));
    }

    let client_tag = compute_auth_tag(b"LFLW-CLI", secret, &srv.server_nonce, &client_nonce);
    let auth_bytes = bincode::serialize(&ClientAuth { client_tag })
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write_plain_frame(&mut stream, &auth_bytes).await?;

    let key_bytes = derive_session_key(secret, &client_nonce, &srv.server_nonce);
    let key = Key::<Aes256Gcm>::from_slice(&key_bytes);
    let (read_half, write_half) = tokio::io::split(stream);

    Ok((
        srv.peer_info,
        EncryptedReader::new(read_half, Aes256Gcm::new(key), 0x02), // server -> client
        EncryptedWriter::new(write_half, Aes256Gcm::new(key), 0x01), // client -> server
    ))
}

/// Lightweight unauthenticated discovery probe over TCP so active `/24` LAN scans
/// work reliably even when Wi-Fi routers block UDP broadcast or multicast.
pub async fn client_probe<S>(mut stream: S) -> io::Result<PeerInfo>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    stream.write_all(PROBE_MAGIC).await?;
    stream.flush().await?;

    let mut magic = [0u8; 4];
    stream.read_exact(&mut magic).await?;
    if &magic != PROBE_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid probe reply magic",
        ));
    }
    let payload = read_plain_frame(&mut stream).await?;
    bincode::deserialize(&payload).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub async fn server_reply_probe<S>(mut stream: S, local_info: &PeerInfo) -> io::Result<()>
where
    S: AsyncWrite + Unpin,
{
    stream.write_all(PROBE_MAGIC).await?;
    let payload = bincode::serialize(local_info)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write_plain_frame(&mut stream, &payload).await
}

pub async fn server_handshake<S>(
    mut stream: S,
    secret: &str,
    local_info: PeerInfo,
) -> io::Result<(
    StreamKind,
    PeerInfo,
    EncryptedReader<tokio::io::ReadHalf<S>>,
    EncryptedWriter<tokio::io::WriteHalf<S>>,
)>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut magic = [0u8; 4];
    stream.read_exact(&mut magic).await?;
    if &magic != PROTOCOL_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid client protocol magic",
        ));
    }
    let cli_bytes = read_plain_frame(&mut stream).await?;
    let cli: ClientHello = bincode::deserialize(&cli_bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    if cli.version != PROTOCOL_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("protocol version mismatch: client={}", cli.version),
        ));
    }

    let mut server_nonce = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut server_nonce);
    let server_tag = compute_auth_tag(b"LFLW-SRV", secret, &cli.client_nonce, &server_nonce);

    stream.write_all(PROTOCOL_MAGIC).await?;
    let srv_hello = ServerHello {
        version: PROTOCOL_VERSION,
        server_nonce,
        peer_info: local_info,
        server_tag,
    };
    let srv_bytes = bincode::serialize(&srv_hello)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write_plain_frame(&mut stream, &srv_bytes).await?;

    let auth_bytes = read_plain_frame(&mut stream).await?;
    let auth: ClientAuth = bincode::deserialize(&auth_bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let expected_cli_tag =
        compute_auth_tag(b"LFLW-CLI", secret, &server_nonce, &cli.client_nonce);
    if expected_cli_tag != auth.client_tag {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "pairing key mismatch (client auth failed)",
        ));
    }

    let key_bytes = derive_session_key(secret, &cli.client_nonce, &server_nonce);
    let key = Key::<Aes256Gcm>::from_slice(&key_bytes);
    let (read_half, write_half) = tokio::io::split(stream);

    Ok((
        cli.stream_kind,
        cli.peer_info,
        EncryptedReader::new(read_half, Aes256Gcm::new(key), 0x01), // client -> server
        EncryptedWriter::new(write_half, Aes256Gcm::new(key), 0x02), // server -> client
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn encrypted_handshake_and_roundtrip() {
        let (a, b) = tokio::io::duplex(256 * 1024);
        let cli_info = PeerInfo {
            instance_id: "cli-1".into(),
            hostname: "omarchy".into(),
            os: "Linux".into(),
            listen_port: 24800,
        };
        let srv_info = PeerInfo {
            instance_id: "srv-1".into(),
            hostname: "DESKTOP-WIN".into(),
            os: "Windows".into(),
            listen_port: 24800,
        };

        let srv_task = tokio::spawn({
            let srv_info = srv_info.clone();
            async move { server_handshake(b, "secret123", srv_info).await }
        });
        let (got_srv, mut cli_r, mut cli_w) =
            client_handshake(a, StreamKind::Input, "secret123", cli_info.clone())
                .await
                .unwrap();
        let (kind, got_cli, mut srv_r, mut srv_w) = srv_task.await.unwrap().unwrap();

        assert_eq!(kind, StreamKind::Input);
        assert_eq!(got_srv, srv_info);
        assert_eq!(got_cli, cli_info);

        let msgs = vec![
            WireMessage::Enter {
                edge: Edge::Left,
                pos: 0.42,
            },
            WireMessage::MouseMove { dx: 12.5, dy: -4.25 },
            WireMessage::Key {
                evdev: 30,
                pressed: true,
            },
            WireMessage::ClipboardText("Halo dari Linux ke Windows! 🚀".into()),
            WireMessage::ClipboardPng(vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4]),
            WireMessage::LinkEdge {
                my_edge: Edge::Right,
            },
            WireMessage::SplitKey {
                evdev: 30,
                pressed: true,
            },
            WireMessage::Leave { pos: 0.5 },
        ];

        for m in &msgs {
            cli_w.send(m).await.unwrap();
            let recvd = srv_r.recv().await.unwrap();
            assert_eq!(&recvd, m);
        }

        srv_w.send(&WireMessage::Pong(999)).await.unwrap();
        assert_eq!(cli_r.recv().await.unwrap(), WireMessage::Pong(999));
    }

    #[tokio::test]
    async fn wrong_secret_fails_handshake() {
        let (a, b) = tokio::io::duplex(4096);
        let info = PeerInfo {
            instance_id: "x".into(),
            hostname: "h".into(),
            os: "Linux".into(),
            listen_port: 24800,
        };
        let srv = tokio::spawn({
            let info = info.clone();
            async move { server_handshake(b, "correct-pin", info).await }
        });
        let cli_res = client_handshake(a, StreamKind::Input, "wrong-pin", info).await;
        assert!(cli_res.is_err());
        let _ = srv.await;
    }

    #[tokio::test]
    async fn tcp_probe_returns_peer_info() {
        let (a, b) = tokio::io::duplex(4096);
        let srv_info = PeerInfo {
            instance_id: "win-123".into(),
            hostname: "DESKTOP-WIN".into(),
            os: "Windows".into(),
            listen_port: 24800,
        };
        let expected = srv_info.clone();
        let srv = tokio::spawn(async move { server_reply_probe(b, &srv_info).await });
        let got = client_probe(a).await.unwrap();
        assert_eq!(got, expected);
        srv.await.unwrap().unwrap();
    }
}
