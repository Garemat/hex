//! The keyboard. At the prompt the terminal works as usual (line editing,
//! echo); while hex-chat is busy it reads keys one by one, so Esc stops the
//! agent at once, as in Claude Code. Ctrl-C stops it too, everywhere. Keys
//! typed while busy are dropped rather than sent later unseen.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::mpsc;

enum Key {
    Line(String),
    // Only the unix key reader sends it (Esc while busy).
    #[cfg_attr(not(unix), allow(dead_code))]
    Stop,
}

pub struct Input {
    rx: mpsc::UnboundedReceiver<Key>,
    busy: Arc<AtomicBool>,
    #[cfg(unix)]
    term: Option<unix::Term>,
}

impl Input {
    /// Read the terminal on a thread of its own (stdin already read, for
    /// piped input: lines then just end).
    pub fn start() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let busy = Arc::new(AtomicBool::new(false));
        #[cfg(unix)]
        let term = unix::Term::get();
        #[cfg(unix)]
        {
            let busy = busy.clone();
            let keys = term.is_some();
            std::thread::spawn(move || unix::read(tx, busy, keys));
        }
        #[cfg(not(unix))]
        std::thread::spawn(move || {
            use std::io::BufRead;
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                if tx.send(Key::Line(line)).is_err() {
                    break;
                }
            }
        });
        Self {
            rx,
            busy,
            #[cfg(unix)]
            term,
        }
    }

    /// Whether Esc can stop it here (Windows: Ctrl-C only, for now).
    pub fn esc_works(&self) -> bool {
        #[cfg(unix)]
        return self.term.is_some();
        #[cfg(not(unix))]
        false
    }

    /// Keys one by one (busy) or lines as usual (at a prompt).
    pub fn busy(&self, on: bool) {
        self.busy.store(on, Ordering::SeqCst);
        #[cfg(unix)]
        if let Some(t) = &self.term {
            t.keys(on);
        }
    }

    /// The next line typed; `None` at the end of input (Ctrl-D).
    pub async fn line(&mut self) -> Option<String> {
        self.busy(false);
        loop {
            match self.rx.recv().await? {
                Key::Line(l) => return Some(l),
                Key::Stop => continue,
            }
        }
    }

    /// Resolves when the developer asks to stop: Esc, or Ctrl-C.
    pub async fn stop(&mut self) {
        self.busy(true);
        loop {
            tokio::select! {
                k = self.rx.recv() => match k {
                    Some(Key::Stop) => return,
                    Some(Key::Line(_)) => continue,
                    // No more input (piped): only Ctrl-C is left.
                    None => {
                        let _ = tokio::signal::ctrl_c().await;
                        return;
                    }
                },
                _ = tokio::signal::ctrl_c() => return,
            }
        }
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        self.busy(false);
    }
}

#[cfg(unix)]
mod unix {
    use super::Key;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::mpsc;

    /// The terminal's settings as found, to go back to.
    pub struct Term {
        cooked: libc::termios,
    }

    impl Term {
        pub fn get() -> Option<Self> {
            if unsafe { libc::isatty(0) } != 1 {
                return None;
            }
            let mut t: libc::termios = unsafe { std::mem::zeroed() };
            (unsafe { libc::tcgetattr(0, &mut t) } == 0).then_some(Self { cooked: t })
        }

        /// Keys one by one without echo (busy), or as found. Signals and
        /// output processing are left alone, so Ctrl-C and printing work.
        pub fn keys(&self, on: bool) {
            let mut t = self.cooked;
            if on {
                t.c_lflag &= !(libc::ICANON | libc::ECHO);
                t.c_cc[libc::VMIN] = 1;
                t.c_cc[libc::VTIME] = 0;
            }
            unsafe { libc::tcsetattr(0, libc::TCSANOW, &t) };
        }
    }

    fn ready(ms: i32) -> bool {
        let mut p = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        unsafe { libc::poll(&mut p, 1, ms) > 0 }
    }

    fn byte() -> Option<u8> {
        let mut b = 0u8;
        let n = unsafe { libc::read(0, (&mut b as *mut u8).cast(), 1) };
        (n == 1).then_some(b)
    }

    pub fn read(tx: mpsc::UnboundedSender<Key>, busy: Arc<AtomicBool>, keys: bool) {
        let mut line = Vec::new();
        while let Some(b) = byte() {
            if keys && busy.load(Ordering::SeqCst) {
                line.clear();
                // Esc on its own stops; an arrow or function key starts
                // with Esc too, but its other bytes follow at once.
                if b == 0x1b {
                    if ready(30) {
                        while ready(5) {
                            let _ = byte();
                        }
                    } else if tx.send(Key::Stop).is_err() {
                        return;
                    }
                }
                continue;
            }
            if b == b'\n' {
                let text = String::from_utf8_lossy(&line)
                    .trim_end_matches('\r')
                    .to_owned();
                line.clear();
                if tx.send(Key::Line(text)).is_err() {
                    return;
                }
            } else {
                line.push(b);
            }
        }
    }
}
