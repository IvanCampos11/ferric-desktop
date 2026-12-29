//! The global download speed limit, shared by every fetcher (server and LAN).
//!
//! A fetcher asks for its turn after each piece it reads, so the time spent
//! waiting never counts towards a read timeout, and the socket's flow control
//! slows the sender down. Turns are handed out in order.

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use tokio::time::Instant;

/// The lowest limit. Below this, pieces would be so far apart that senders
/// give up on the connection (a LAN peer does after 30 s).
pub const MIN_RATE: u64 = 64 << 10;
/// Unused allowance kept for a burst, as time at the current rate.
const BURST: Duration = Duration::from_millis(250);
/// How long a waiter sleeps before looking at the rate again.
const STEP: Duration = Duration::from_millis(100);

#[derive(Default)]
pub struct Limiter {
    /// Bytes per second; 0 = unlimited.
    rate: AtomicU64,
    /// Bytes that may still be taken (negative: owed) and when it was counted.
    bucket: tokio::sync::Mutex<Option<(f64, Instant)>>,
}

impl Limiter {
    /// Applies to downloads that are already running, too.
    pub fn set(&self, rate: u64) {
        self.rate.store(normalize(rate), Ordering::Relaxed);
    }

    pub fn rate(&self) -> u64 {
        self.rate.load(Ordering::Relaxed)
    }

    /// How many connections to open at once: with a low limit, fewer, so each
    /// one still gets data every few seconds.
    pub fn connections(&self, max: usize) -> usize {
        match self.rate() {
            0 => max,
            r => ((r / MIN_RATE) as usize).clamp(1, max.max(1)),
        }
    }

    /// Counts `n` received bytes and waits until the limit allows more.
    pub async fn take(&self, n: u64) {
        if self.rate() == 0 {
            return;
        }
        // Held while waiting: the lock is fair, so no fetcher is starved.
        let mut bucket = self.bucket.lock().await;
        let mut owed = n as f64;
        loop {
            let rate = self.rate();
            if rate == 0 {
                *bucket = None;
                return;
            }
            let now = Instant::now();
            let burst = rate as f64 * BURST.as_secs_f64();
            let (mut left, at) = bucket.unwrap_or((0.0, now));
            left = (left + now.duration_since(at).as_secs_f64() * rate as f64).min(burst);
            left -= std::mem::take(&mut owed);
            *bucket = Some((left, now));
            if left >= 0.0 {
                return;
            }
            let wait = Duration::from_secs_f64(-left / rate as f64);
            tokio::time::sleep(wait.min(STEP)).await;
        }
    }
}

/// 0 stays unlimited; anything else is at least `MIN_RATE`.
pub fn normalize(rate: u64) -> u64 {
    if rate == 0 {
        0
    } else {
        rate.max(MIN_RATE)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn low_limits_use_fewer_connections() {
        let l = Limiter::default();
        assert_eq!(l.connections(8), 8);
        l.set(1);
        assert_eq!(l.rate(), MIN_RATE);
        assert_eq!(l.connections(8), 1);
        l.set(3 * MIN_RATE);
        assert_eq!(l.connections(8), 3);
        l.set(100 << 20);
        assert_eq!(l.connections(8), 8);
        l.set(0);
        assert_eq!(l.rate(), 0);
    }

    #[tokio::test]
    async fn the_limit_is_shared_by_all_fetchers() {
        let l = Arc::new(Limiter::default());
        l.set(1 << 20);
        let start = Instant::now();
        let tasks: Vec<_> = (0..4)
            .map(|_| {
                let l = l.clone();
                tokio::spawn(async move {
                    for _ in 0..2 {
                        l.take(64 << 10).await;
                    }
                })
            })
            .collect();
        for t in tasks {
            t.await.unwrap();
        }
        // 512 KiB at 1 MiB/s.
        assert!(start.elapsed() >= Duration::from_millis(450));
    }

    #[tokio::test]
    async fn lifting_the_limit_frees_waiting_fetchers() {
        let l = Arc::new(Limiter::default());
        l.set(MIN_RATE);
        let waiting = tokio::spawn({
            let l = l.clone();
            // Minutes at this rate.
            async move { l.take(64 << 20).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        l.set(0);
        tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .expect("still waiting")
            .unwrap();
    }
}
