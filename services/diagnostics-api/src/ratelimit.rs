//! In-memory token buckets, per install id and per client IP. State lives in the process,
//! which is fine for a single Fly machine (a restart refills every bucket).

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Mutex;
use std::time::Instant;

use uuid::Uuid;

/// Buckets holding `per_hour` tokens, refilled continuously at `per_hour` per hour.
pub struct TokenBuckets<K> {
    capacity: f64,
    map: Mutex<HashMap<K, (f64, Instant)>>,
}

impl<K: Hash + Eq + Clone> TokenBuckets<K> {
    pub fn new(per_hour: u32) -> Self {
        let capacity = f64::from(per_hour.max(1));
        TokenBuckets { capacity, map: Mutex::new(HashMap::new()) }
    }

    fn refilled(&self, (tokens, at): (f64, Instant), now: Instant) -> f64 {
        let elapsed = now.saturating_duration_since(at).as_secs_f64();
        (tokens + elapsed * self.capacity / 3600.0).min(self.capacity)
    }

    pub fn check(&self, key: &K) -> Result<(), u32> {
        self.check_at(key, Instant::now())
    }

    /// Takes one token for `key`; `Err(retry_after_s)` when the bucket is empty.
    pub fn check_at(&self, key: &K, now: Instant) -> Result<(), u32> {
        let mut map = self.map.lock().unwrap_or_else(|p| p.into_inner());
        let tokens = match map.get(key) {
            Some(&b) => self.refilled(b, now),
            None => self.capacity,
        };
        if tokens >= 1.0 {
            map.insert(key.clone(), (tokens - 1.0, now));
            Ok(())
        } else {
            map.insert(key.clone(), (tokens, now));
            // Seconds until one whole token is back (rounded up, at least 1).
            let wait = ((1.0 - tokens) * 3600.0 / self.capacity - 1e-9).ceil();
            Err((wait as u32).max(1))
        }
    }

    /// Forgets buckets that are full again (they behave exactly like new ones).
    pub fn prune(&self, now: Instant) {
        let mut map = self.map.lock().unwrap_or_else(|p| p.into_inner());
        map.retain(|_, b| self.refilled(*b, now) < self.capacity);
    }

    pub fn len(&self) -> usize {
        self.map.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

pub struct RateLimiter {
    pub per_install: TokenBuckets<Uuid>,
    pub per_ip: TokenBuckets<String>,
}

impl RateLimiter {
    pub fn new(per_install_per_hour: u32, per_ip_per_hour: u32) -> Self {
        RateLimiter { per_install: TokenBuckets::new(per_install_per_hour), per_ip: TokenBuckets::new(per_ip_per_hour) }
    }

    pub fn prune(&self) {
        let now = Instant::now();
        self.per_install.prune(now);
        self.per_ip.prune(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn allows_the_hourly_budget_then_refuses_with_retry_after() {
        let b = TokenBuckets::new(30);
        let t0 = Instant::now();
        for _ in 0..30 {
            assert_eq!(b.check_at(&"a", t0), Ok(()));
        }
        // One token comes back every 120 s.
        assert_eq!(b.check_at(&"a", t0), Err(120));
        assert_eq!(b.check_at(&"a", t0 + Duration::from_secs(60)), Err(60));
        assert_eq!(b.check_at(&"a", t0 + Duration::from_secs(120)), Ok(()));
        assert!(b.check_at(&"a", t0 + Duration::from_secs(120)).is_err());
    }

    #[test]
    fn keys_are_independent() {
        let b = TokenBuckets::new(1);
        let t0 = Instant::now();
        assert!(b.check_at(&"a", t0).is_ok());
        assert!(b.check_at(&"a", t0).is_err());
        assert!(b.check_at(&"b", t0).is_ok());
    }

    #[test]
    fn refill_is_capped_at_the_budget() {
        let b = TokenBuckets::new(2);
        let t0 = Instant::now();
        assert!(b.check_at(&"a", t0).is_ok());
        let later = t0 + Duration::from_secs(10 * 3600);
        assert!(b.check_at(&"a", later).is_ok());
        assert!(b.check_at(&"a", later).is_ok());
        assert!(b.check_at(&"a", later).is_err());
    }

    #[test]
    fn retry_after_is_at_least_one_second() {
        let b = TokenBuckets::new(3600 * 10);
        let t0 = Instant::now();
        for _ in 0..36000 {
            let _ = b.check_at(&"a", t0);
        }
        assert_eq!(b.check_at(&"a", t0), Err(1));
    }

    #[test]
    fn prune_drops_only_full_buckets() {
        let b = TokenBuckets::new(2);
        let t0 = Instant::now();
        b.check_at(&"a", t0).unwrap();
        b.check_at(&"b", t0 + Duration::from_secs(1800)).unwrap();
        b.prune(t0 + Duration::from_secs(1800 + 60));
        assert_eq!(b.len(), 1, "a refilled after 30 min, b did not");
    }
}
