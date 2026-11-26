use std::collections::VecDeque;

/// Fixed-capacity byte ring buffer of recent PTY output.
pub struct Scrollback {
    buf: VecDeque<u8>,
    cap: usize,
}

impl Scrollback {
    pub fn new(cap: usize) -> Self {
        Self {
            buf: VecDeque::with_capacity(cap.min(64 * 1024)),
            cap,
        }
    }

    pub fn push(&mut self, data: &[u8]) {
        let data = &data[data.len().saturating_sub(self.cap)..];
        let overflow = (self.buf.len() + data.len()).saturating_sub(self.cap);
        self.buf.drain(..overflow);
        self.buf.extend(data);
    }

    pub fn snapshot(&self) -> Vec<u8> {
        let (a, b) = self.buf.as_slices();
        [a, b].concat()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_most_recent_bytes() {
        let mut sb = Scrollback::new(4);
        sb.push(b"ab");
        sb.push(b"cde");
        assert_eq!(sb.snapshot(), b"bcde");
        sb.push(b"0123456789");
        assert_eq!(sb.snapshot(), b"6789");
    }
}
