//! Spacing requests out.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

/// Hands out evenly spaced turns.
pub struct RateLimit {
    gap: Duration,
    next: Mutex<Option<Instant>>,
}

impl RateLimit {
    pub fn per_second(count: u32) -> Self {
        Self {
            gap: Duration::from_secs(1) / count,
            next: Mutex::new(None),
        }
    }

    /// Wait for a turn.
    pub async fn wait(&self) {
        let turn = {
            let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            let turn = next.map_or(now, |next| next.max(now));
            *next = Some(turn + self.gap);
            turn
        };
        tokio::time::sleep_until(turn).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn turns_are_spaced_and_idle_time_is_not_saved_up() {
        let limit = RateLimit::per_second(5);
        let start = Instant::now();
        for _ in 0..6 {
            limit.wait().await;
        }
        assert_eq!(start.elapsed().as_millis(), 1000);
        tokio::time::sleep(Duration::from_secs(60)).await;
        let start = Instant::now();
        limit.wait().await;
        limit.wait().await;
        assert_eq!(start.elapsed().as_millis(), 200);
    }
}
