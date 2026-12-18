use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardContent {
    Text(String),
    Png(Vec<u8>),
}

impl ClipboardContent {
    pub fn hash(&self) -> [u8; 32] {
        let mut h = Sha256::new();
        match self {
            ClipboardContent::Text(s) => {
                h.update(b"TEXT:");
                h.update(s.as_bytes());
            }
            ClipboardContent::Png(bytes) => {
                h.update(b"PNG:");
                h.update(bytes);
            }
        }
        h.finalize().into()
    }

    pub fn summary(&self) -> String {
        match self {
            ClipboardContent::Text(s) => {
                let chars = s.chars().count();
                let preview: String = s
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(28)
                    .collect();
                if chars > 28 {
                    format!("Text ({chars} chars): \"{preview}...\"")
                } else {
                    format!("Text ({chars} chars): \"{preview}\"")
                }
            }
            ClipboardContent::Png(bytes) => {
                let kb = bytes.len() / 1024;
                format!("Image PNG ({kb} KB)")
            }
        }
    }

    #[allow(dead_code)]
    pub fn byte_len(&self) -> usize {
        match self {
            ClipboardContent::Text(s) => s.len(),
            ClipboardContent::Png(b) => b.len(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum ClipboardEvent {
    LocalChanged(ClipboardContent),
    Status(String),
    Error(String),
}

#[derive(Debug, Clone)]
pub enum ClipboardCommand {
    ApplyRemote(ClipboardContent),
    SetEnabled(bool),
    #[allow(dead_code)]
    SetMaxBytes(usize),
    Shutdown,
}

pub struct ClipboardHandle {
    pub cmd_tx: mpsc::UnboundedSender<ClipboardCommand>,
    pub event_rx: mpsc::UnboundedReceiver<ClipboardEvent>,
    pub(crate) wake_fn: Box<dyn Fn() + Send + Sync>,
}

impl ClipboardHandle {
    pub fn send(&self, cmd: ClipboardCommand) {
        let _ = self.cmd_tx.send(cmd);
        (self.wake_fn)();
    }
}

pub fn spawn_clipboard(enabled: bool, max_bytes: usize) -> ClipboardHandle {
    #[cfg(target_os = "linux")]
    {
        crate::platform::linux::clipboard::spawn_linux_clipboard(enabled, max_bytes)
    }
    #[cfg(target_os = "windows")]
    {
        crate::platform::windows::clipboard::spawn_windows_clipboard(enabled, max_bytes)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
        let (_event_tx, event_rx) = mpsc::unbounded_channel();
        ClipboardHandle {
            cmd_tx,
            event_rx,
            wake_fn: Box::new(|| {}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_hash_distinguishes_text_and_png() {
        let a = ClipboardContent::Text("abc".into());
        let b = ClipboardContent::Png(b"abc".to_vec());
        assert_ne!(a.hash(), b.hash());
        assert_eq!(a.hash(), ClipboardContent::Text("abc".into()).hash());
    }
}
