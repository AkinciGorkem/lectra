use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::error::{AppError, AppResult};

const BYTES_PER_KIB: u64 = 1024;
const MIN_BURST_BYTES: u64 = 64 * 1024;
const NANOS_PER_SEC: u128 = 1_000_000_000;
const MIN_WAIT_SLEEP: Duration = Duration::from_millis(1);

const fn bytes_per_sec(limit_kbps: u64) -> u128 {
    (limit_kbps as u128).saturating_mul(BYTES_PER_KIB as u128)
}

fn burst_capacity_bytes(limit_kbps: u64) -> u64 {
    limit_kbps
        .saturating_mul(BYTES_PER_KIB)
        .max(MIN_BURST_BYTES)
}

fn burst_capacity_nanos(limit_kbps: u64) -> u128 {
    u128::from(burst_capacity_bytes(limit_kbps)).saturating_mul(NANOS_PER_SEC)
}

#[derive(Debug)]
struct BucketState {
    limit_kbps: u64,
    // Fixed-point nano-bytes (1 byte = 1_000_000_000 units) for exact integer refill math.
    tokens_nanos: u128,
    last_refill: Instant,
}

impl BucketState {
    fn refill(&mut self, now: Instant) {
        if self.limit_kbps == 0 {
            self.last_refill = now;
            return;
        }
        let elapsed_nanos = now.saturating_duration_since(self.last_refill).as_nanos();
        self.last_refill = now;
        if elapsed_nanos > 0 {
            let added_nanos = elapsed_nanos.saturating_mul(bytes_per_sec(self.limit_kbps));
            let capacity = burst_capacity_nanos(self.limit_kbps);
            self.tokens_nanos = self.tokens_nanos.saturating_add(added_nanos).min(capacity);
        }
    }
}

#[derive(Debug)]
pub struct TokenBucket {
    state: Mutex<BucketState>,
    limit_changed: Notify,
}

impl TokenBucket {
    #[must_use]
    pub fn new(max_bandwidth_kbps: u64) -> Self {
        let tokens_nanos = if max_bandwidth_kbps > 0 {
            burst_capacity_nanos(max_bandwidth_kbps)
        } else {
            0
        };
        Self {
            state: Mutex::new(BucketState {
                limit_kbps: max_bandwidth_kbps,
                tokens_nanos,
                last_refill: Instant::now(),
            }),
            limit_changed: Notify::new(),
        }
    }

    #[must_use]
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
                guard.tokens_nanos = 0;
            } else if prev == 0 {
                guard.tokens_nanos = burst_capacity_nanos(kbps);
            } else {
                guard.tokens_nanos = guard.tokens_nanos.min(burst_capacity_nanos(kbps));
            }
        }
        self.limit_changed.notify_waiters();
    }

    /// Consumes `bytes` tokens from the bucket, waiting asynchronously when throttled.
    ///
    /// # Errors
    ///
    /// Returns `AppError::Cancelled` if `cancel` is triggered before tokens become available.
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

                let capacity_bytes = burst_capacity_bytes(guard.limit_kbps);
                let max_step = usize::try_from(capacity_bytes).unwrap_or(usize::MAX).max(1);
                let step = remaining.min(max_step);
                let step_nanos = u128::try_from(step)
                    .unwrap_or(u128::MAX)
                    .saturating_mul(NANOS_PER_SEC);

                if guard.tokens_nanos >= step_nanos {
                    guard.tokens_nanos -= step_nanos;
                    remaining -= step;
                    None
                } else {
                    let deficit_nanos = step_nanos - guard.tokens_nanos;
                    let rate = bytes_per_sec(guard.limit_kbps);
                    let wait_nanos = deficit_nanos.div_ceil(rate);
                    let wait = Duration::from_nanos(u64::try_from(wait_nanos).unwrap_or(u64::MAX));
                    Some(wait.max(MIN_WAIT_SLEEP))
                }
            };

            if let Some(wait) = wait_duration {
                tokio::select! {
                    () = cancel.cancelled() => return Err(AppError::Cancelled),
                    () = &mut changed => {}
                    () = tokio::time::sleep(wait) => {}
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[tokio::test]
    async fn unlimited_bucket_completes_immediately() {
        let bucket = TokenBucket::new(0);
        let cancel = CancellationToken::new();
        let start = Instant::now();

        bucket.acquire(10 * 1024 * 1024, &cancel).await.unwrap();
        bucket.acquire(0, &cancel).await.unwrap();

        assert_eq!(bucket.limit_kbps(), 0);
        assert!(start.elapsed() < Duration::from_millis(50));
    }

    #[tokio::test]
    async fn throttled_bucket_delays_transfer_measurably() {
        let bucket = TokenBucket::new(200);
        let cancel = CancellationToken::new();

        bucket.acquire(200 * 1024, &cancel).await.unwrap();

        let start = Instant::now();
        bucket.acquire(10 * 1024, &cancel).await.unwrap();
        let elapsed = start.elapsed();

        assert!(
            elapsed >= Duration::from_millis(30),
            "expected throttled transfer to take > 30ms, took {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(150),
            "expected throttled transfer to finish < 150ms, took {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn cancelled_acquire_returns_cancelled_error() {
        let bucket = Arc::new(TokenBucket::new(1));
        let pre_cancelled = CancellationToken::new();
        pre_cancelled.cancel();
        assert!(matches!(
            bucket.acquire(1024, &pre_cancelled).await,
            Err(AppError::Cancelled)
        ));

        let active_cancel = CancellationToken::new();
        bucket.acquire(64 * 1024, &active_cancel).await.unwrap();

        let cancel_trigger = active_cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(15)).await;
            cancel_trigger.cancel();
        });

        let start = Instant::now();
        let err = bucket.acquire(64 * 1024, &active_cancel).await.unwrap_err();
        assert!(matches!(err, AppError::Cancelled));
        assert!(start.elapsed() < Duration::from_millis(200));
    }

    #[tokio::test]
    async fn setting_limit_to_zero_unblocks_waiting_acquire_immediately() {
        let bucket = Arc::new(TokenBucket::new(1));
        let cancel = CancellationToken::new();

        bucket.acquire(64 * 1024, &cancel).await.unwrap();

        let updater = Arc::clone(&bucket);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            updater.set_limit_kbps(0);
        });

        let start = Instant::now();
        bucket.acquire(64 * 1024, &cancel).await.unwrap();
        let elapsed = start.elapsed();

        assert_eq!(bucket.limit_kbps(), 0);
        assert!(
            elapsed < Duration::from_millis(200),
            "expected set_limit_kbps(0) to unblock promptly, took {elapsed:?}"
        );
    }
}
