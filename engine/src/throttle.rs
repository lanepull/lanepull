use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

struct BucketInner {
    tokens: f64,
    last_refill: Instant,
}

/// Precision async token-bucket bandwidth limiter supporting live rate updates
/// and instantaneous cancellation.
#[derive(Clone)]
pub struct BandwidthLimiter {
    rate_bps: Arc<AtomicU64>,
    inner: Arc<Mutex<BucketInner>>,
}

impl BandwidthLimiter {
    pub fn new(bytes_per_sec: u64) -> Self {
        let initial_burst = if bytes_per_sec > 0 {
            (bytes_per_sec as f64 * 0.25).max(32_768.0)
        } else {
            0.0
        };
        Self {
            rate_bps: Arc::new(AtomicU64::new(bytes_per_sec)),
            inner: Arc::new(Mutex::new(BucketInner {
                tokens: initial_burst,
                last_refill: Instant::now(),
            })),
        }
    }

    pub fn set_limit(&self, bytes_per_sec: u64) {
        self.rate_bps.store(bytes_per_sec, Ordering::Relaxed);
    }

    pub fn limit(&self) -> u64 {
        self.rate_bps.load(Ordering::Relaxed)
    }

    /// Consumes `bytes` from the token bucket, sleeping cooperatively if throttled.
    /// Returns `false` if cancelled while waiting.
    pub async fn acquire(&self, bytes: usize, cancel: &CancellationToken) -> bool {
        if bytes == 0 {
            return true;
        }

        let mut remaining = bytes as f64;
        loop {
            let rate = self.rate_bps.load(Ordering::Relaxed);
            if rate == 0 {
                return true;
            }
            if cancel.is_cancelled() {
                return false;
            }

            let wait_dur = {
                let mut inner = self.inner.lock().await;
                let now = Instant::now();
                let elapsed = now.duration_since(inner.last_refill).as_secs_f64();
                inner.last_refill = now;

                let rate_f = rate as f64;
                // Keep burst small (~250ms of traffic, min 32 KiB) for smooth throughput
                let capacity = (rate_f * 0.25).max(32_768.0);
                inner.tokens = (inner.tokens + elapsed * rate_f).min(capacity);

                if inner.tokens >= remaining {
                    inner.tokens -= remaining;
                    None
                } else {
                    if inner.tokens > 0.0 {
                        remaining -= inner.tokens;
                        inner.tokens = 0.0;
                    }
                    // Sleep just enough for either the remaining chunk or 50ms slice
                    let needed_secs = (remaining / rate_f).min(0.10);
                    Some(Duration::from_secs_f64(needed_secs.max(0.005)))
                }
            };

            match wait_dur {
                None => return true,
                Some(dur) => {
                    tokio::select! {
                        _ = cancel.cancelled() => return false,
                        _ = tokio::time::sleep(dur) => {}
                    }
                }
            }
        }
    }
}
