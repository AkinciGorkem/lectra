use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::error::{AppError, AppResult};

const BYTES_PER_KIB: f64 = 1024.0;
const MIN_BURST_BYTES: f64 = 64.0 * 1024.0;
const MIN_WAIT_SLEEP: Duration = Duration::from_millis(1);

fn burst_capacity(limit_kbps: u64) -> f64 {
    ((limit_kbps as f64) * BYTES_PER_KIB).max(MIN_BURST_BYTES)
}

#[derive(Debug)]
struct BucketState {
    limit_kbps: u64,
    tokens: f64,
    last_refill: Instant,
}

impl BucketState {
    fn refill(&mut self, now: Instant) {
        if self.limit_kbps == 0 {
            self.last_refill = now;
            return;
        }
        let elapsed = now
            .saturating_duration_since(self.last_refill)
            .as_secs_f64();
        self.last_refill = now;
        if elapsed > 0.0 {
            let bytes_per_sec = (self.limit_kbps as f64) * BYTES_PER_KIB;
            let capacity = burst_capacity(self.limit_kbps);
            self.tokens = (self.tokens + elapsed * bytes_per_sec).min(capacity);
        }
    }
}

#[derive(Debug)]
pub struct TokenBucket {
    state: Mutex<BucketState>,
    limit_changed: Notify,
}

impl TokenBucket {
    pub fn new(max_bandwidth_kbps: u64) -> Self {
        let tokens = if max_bandwidth_kbps > 0 {
            burst_capacity(max_bandwidth_kbps)
        } else {
            0.0
        };
        Self {
            state: Mutex::new(BucketState {
                limit_kbps: max_bandwidth_kbps,
                tokens,
                last_refill: Instant::now(),
            }),
            limit_changed: Notify::new(),
        }
    }

    pub fn limit_kbps(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .limit_kbps
    }

    pub fn set_limit_kbps(&self, kbps: u64) {
        {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let prev = guard.limit_kbps;
            guard.refill(Instant::now());
            guard.limit_kbps = kbps;
            if kbps == 0 {
                guard.tokens = 0.0;
            } else if prev == 0 {
                guard.tokens = burst_capacity(kbps);
            } else {
                guard.tokens = guard.tokens.min(burst_capacity(kbps));
            }
        }
        self.limit_changed.notify_waiters();
    }

    pub async fn acquire(&self, bytes: usize, cancel: &CancellationToken) -> AppResult<()> {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        if bytes == 0 {
            return Ok(());
        }

        let mut remaining = bytes;
        while remaining > 0 {
            if cancel.is_cancelled() {
                return Err(AppError::Cancelled);
            }

            // Enable notification before locking so a concurrent set_limit_kbps cannot be missed.
            let changed = self.limit_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();

            let wait_duration = {
                let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                if guard.limit_kbps == 0 {
                    return Ok(());
                }
                guard.refill(Instant::now());

                let capacity = burst_capacity(guard.limit_kbps);
                let max_step = (capacity as usize).max(1);
                let step = remaining.min(max_step);
                let step_f = step as f64;

                if guard.tokens >= step_f {
                    guard.tokens -= step_f;
                    remaining -= step;
                    None
                } else {
                    let deficit = step_f - guard.tokens;
                    let bytes_per_sec = (guard.limit_kbps as f64) * BYTES_PER_KIB;
                    let secs = (deficit / bytes_per_sec).max(0.0);
                    Some(Duration::from_secs_f64(secs).max(MIN_WAIT_SLEEP))
                }
            };

            if let Some(wait) = wait_duration {
                tokio::select! {
                    _ = cancel.cancelled() => return Err(AppError::Cancelled),
                    _ = &mut changed => {}
                    _ = tokio::time::sleep(wait) => {}
                }
            }
        }

        Ok(())
    }
}
