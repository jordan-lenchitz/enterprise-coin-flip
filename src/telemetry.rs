use std::io::{self, Write};
use std::sync::{OnceLock, mpsc};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::fmt::format::FmtSpan;
use tracing_subscriber::{EnvFilter, Registry, layer::SubscriberExt, util::SubscriberInitExt};

#[derive(Clone)]
struct NonBlockingStdout {
    sender: mpsc::SyncSender<Vec<u8>>,
}

struct ChannelWriter {
    sender: mpsc::SyncSender<Vec<u8>>,
    buf: Vec<u8>,
}

impl Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.buf.is_empty() {
            let chunk = std::mem::take(&mut self.buf);
            let _ = self.sender.try_send(chunk);
        }
        Ok(())
    }
}

impl Drop for ChannelWriter {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

impl<'a> MakeWriter<'a> for NonBlockingStdout {
    type Writer = ChannelWriter;

    fn make_writer(&'a self) -> Self::Writer {
        ChannelWriter {
            sender: self.sender.clone(),
            buf: Vec::with_capacity(256),
        }
    }
}

fn non_blocking_stdout() -> NonBlockingStdout {
    static SENDER: OnceLock<mpsc::SyncSender<Vec<u8>>> = OnceLock::new();
    let sender = SENDER
        .get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(8192);
            std::thread::Builder::new()
                .name("telemetry-stdout".to_string())
                .spawn(move || {
                    let mut batch = Vec::with_capacity(64 * 1024);
                    while let Ok(chunk) = rx.recv() {
                        batch.clear();
                        batch.extend_from_slice(&chunk);
                        // Drain bursts before flushing to coalesce stdout syscalls
                        // without holding stdout.lock() while waiting on the channel.
                        while let Ok(more) = rx.try_recv() {
                            batch.extend_from_slice(&more);
                        }
                        let mut out = io::stdout().lock();
                        let _ = out.write_all(&batch);
                        let _ = out.flush();
                    }
                })
                .expect("failed to spawn telemetry writer thread");
            tx
        })
        .clone();
    NonBlockingStdout { sender }
}

pub fn init_telemetry() {
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,enterprise_coin_flip=info,actix_web=info"));

    let formatting_layer = tracing_subscriber::fmt::layer()
        .json()
        .with_writer(non_blocking_stdout())
        .with_target(true)
        .with_thread_ids(true)
        .with_thread_names(true)
        .with_file(true)
        .with_line_number(true)
        .with_span_events(FmtSpan::NONE);

    let _ = Registry::default()
        .with(env_filter)
        .with(formatting_layer)
        .try_init();

    tracing::info!("Enterprise telemetry pipeline initialized successfully");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_channel_writer_flush_and_drop() {
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(8);
        let mk = NonBlockingStdout { sender: tx };

        {
            let mut w = mk.make_writer();
            assert_eq!(w.write(b"hello ").unwrap(), 6);
            assert_eq!(w.write(b"quantum").unwrap(), 7);
            w.flush().unwrap();
            // Flushing an empty buffer should be a no-op
            w.flush().unwrap();
            assert_eq!(w.write(b"tail").unwrap(), 4);
            // Drop triggers final flush
        }

        let first = rx.recv().unwrap();
        let second = rx.recv().unwrap();
        assert_eq!(first, b"hello quantum");
        assert_eq!(second, b"tail");
    }

    #[test]
    fn test_init_telemetry_and_non_blocking_stdout() {
        init_telemetry();
        // Calling a second time must be idempotent (try_init ignores AlreadyInit)
        init_telemetry();
        let mk = non_blocking_stdout();
        let mut w = mk.make_writer();
        assert_eq!(w.write(b"").unwrap(), 0);
        w.flush().unwrap();
    }
}
