//! In-memory token buckets: per install id, per client IP (IPv6 by /64) and a global
//! ceiling on creates. State lives in the process, which is fine for a single instance
//! (a restart or scale-to-zero refills every bucket). Each map holds at most [`MAX_KEYS`] buckets.

use std::collections::HashMap;
use std::hash::Hash;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::Instant;

use uuid::Uuid;

/// Most buckets one limiter keeps in memory.
pub const MAX_KEYS: usize = 100_000;
/// Creates accepted per hour across all clients (default of `GLOBAL_CREATES_PER_HOUR`).
pub const GLOBAL_CREATES_PER_HOUR: u32 = 30;
/// Creates one client IP may make per hour (default of `PER_IP_CREATES_PER_HOUR`), so a
/// single client cannot use up the global ceiling.
pub const PER_IP_CREATES_PER_HOUR: u32 = 6;
/// `POST /internal/reap` calls per client IP per hour.
pub const REAP_PER_IP_PER_HOUR: u32 = 10;

/// `POST /internal/triage` calls per client IP per hour.
pub const TRIAGE_PER_IP_PER_HOUR: u32 = 10;

/// `/api/agent/*` calls per client IP per hour (all agent routes share it).
pub const AGENT_PER_IP_PER_HOUR: u32 = 30;

/// The per-IP limiter key: an IPv4 address, or the /64 of an IPv6 address (one
/// subscriber usually gets a whole /64). IPv4-mapped IPv6 counts as IPv4.
pub fn ip_key(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => {
                let s = v6.segments();
                let net = std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0);
                format!("{net}/64")
            }
        },
    }
}

/// Buckets holding `per_hour` tokens, refilled continuously at `per_hour` per hour.
pub struct TokenBuckets<K> {
    capacity: f64,
    max_keys: usize,
    map: Mutex<HashMap<K, (f64, Instant)>>,
}

impl<K: Hash + Eq + Clone> TokenBuckets<K> {
    pub fn new(per_hour: u32) -> Self {
        Self::with_max_keys(per_hour, MAX_KEYS)
    }

    pub fn with_max_keys(per_hour: u32, max_keys: usize) -> Self {
        let capacity = f64::from(per_hour.max(1));
        TokenBuckets { capacity, max_keys, map: Mutex::new(HashMap::new()) }
    }

    fn wait_s(&self, tokens: f64) -> u32 {
        // Seconds until one whole token is back (rounded up, at least 1).
        let wait = ((1.0 - tokens) * 3600.0 / self.capacity - 1e-9).ceil();
        (wait as u32).max(1)
    }

    /// Makes room for a new key in a full map: drops refilled buckets, else evicts the
    /// oldest bucket that is not throttled. `Err(retry_after_s)` when every bucket is
    /// throttled (evicting one would reset an abuser's limit): fail closed.
    fn make_room(&self, map: &mut HashMap<K, (f64, Instant)>, now: Instant) -> Result<(), u32> {
        map.retain(|_, b| self.refilled(*b, now) < self.capacity);
        if map.len() < self.max_keys {
            return Ok(());
        }
        let oldest = map
            .iter()
            .filter(|(_, b)| self.refilled(**b, now) >= 1.0)
            .min_by_key(|(_, (_, at))| *at)
            .map(|(k, _)| k.clone());
        match oldest {
            Some(k) => {
                map.remove(&k);
                Ok(())
            }
            None => {
                let soonest = map.values().map(|b| self.refilled(*b, now)).fold(0.0, f64::max);
                Err(self.wait_s(soonest))
            }
        }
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
            None => {
                if map.len() >= self.max_keys {
                    self.make_room(&mut map, now)?;
                }
                self.capacity
            }
        };
        if tokens >= 1.0 {
            map.insert(key.clone(), (tokens - 1.0, now));
            Ok(())
        } else {
            map.insert(key.clone(), (tokens, now));
            Err(self.wait_s(tokens))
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

    pub fn keys(&self) -> Vec<K> {
        self.map.lock().unwrap().keys().cloned().collect()
    }
}

pub struct RateLimiter {
    pub per_install: TokenBuckets<Uuid>,
    /// Keyed by [`ip_key`].
    pub per_ip: TokenBuckets<String>,
    /// Creates per client IP (on top of `per_ip`), keyed by [`ip_key`].
    pub per_ip_create: TokenBuckets<String>,
    /// Creates across all clients.
    pub global_create: TokenBuckets<()>,
    /// `POST /internal/reap` per client IP, separate from `per_ip`.
    pub per_ip_reap: TokenBuckets<String>,
    /// `POST /internal/triage` per client IP, separate from `per_ip`.
    pub per_ip_triage: TokenBuckets<String>,
    /// All `/api/agent/*` routes per client IP, separate from `per_ip`.
    pub per_ip_agent: TokenBuckets<String>,
}

impl RateLimiter {
    /// With the default create limits ([`PER_IP_CREATES_PER_HOUR`], [`GLOBAL_CREATES_PER_HOUR`])
    /// and reap limit ([`REAP_PER_IP_PER_HOUR`]).
    pub fn new(per_install_per_hour: u32, per_ip_per_hour: u32) -> Self {
        Self::with_limits(
            per_install_per_hour,
            per_ip_per_hour,
            PER_IP_CREATES_PER_HOUR,
            GLOBAL_CREATES_PER_HOUR,
            REAP_PER_IP_PER_HOUR,
        )
    }

    /// A global create ceiling with no separate per-IP create limit (it equals the ceiling).
    pub fn with_global(per_install_per_hour: u32, per_ip_per_hour: u32, creates_per_hour: u32) -> Self {
        Self::with_limits(
            per_install_per_hour,
            per_ip_per_hour,
            creates_per_hour,
            creates_per_hour,
            REAP_PER_IP_PER_HOUR,
        )
    }

    pub fn with_limits(
        per_install_per_hour: u32,
        per_ip_per_hour: u32,
        per_ip_creates_per_hour: u32,
        global_creates_per_hour: u32,
        reap_per_ip_per_hour: u32,
    ) -> Self {
        RateLimiter {
            per_install: TokenBuckets::new(per_install_per_hour),
            per_ip: TokenBuckets::new(per_ip_per_hour),
            per_ip_create: TokenBuckets::new(per_ip_creates_per_hour),
            global_create: TokenBuckets::new(global_creates_per_hour),
            per_ip_reap: TokenBuckets::new(reap_per_ip_per_hour),
            per_ip_triage: TokenBuckets::new(TRIAGE_PER_IP_PER_HOUR),
            per_ip_agent: TokenBuckets::new(AGENT_PER_IP_PER_HOUR),
        }
    }

    pub fn prune(&self) {
        let now = Instant::now();
        self.per_install.prune(now);
        self.per_ip.prune(now);
        self.per_ip_create.prune(now);
        self.global_create.prune(now);
        self.per_ip_reap.prune(now);
        self.per_ip_triage.prune(now);
        self.per_ip_agent.prune(now);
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

    #[test]
    fn a_full_map_evicts_the_oldest_unthrottled_bucket() {
        let b = TokenBuckets::with_max_keys(10, 2);
        let t0 = Instant::now();
        b.check_at(&"a", t0).unwrap();
        b.check_at(&"b", t0 + Duration::from_secs(1)).unwrap();
        b.check_at(&"c", t0 + Duration::from_secs(2)).unwrap();
        assert_eq!(b.len(), 2);
        // "a" was evicted, so it starts over; "b" was not.
        let keys = b.keys();
        assert!(keys.contains(&"b") && keys.contains(&"c"), "{keys:?}");
    }

    #[test]
    fn a_full_map_of_throttled_buckets_fails_closed() {
        let b = TokenBuckets::with_max_keys(1, 2);
        let t0 = Instant::now();
        b.check_at(&"a", t0).unwrap();
        b.check_at(&"b", t0).unwrap();
        let retry = b.check_at(&"c", t0).unwrap_err();
        assert!(retry >= 1);
        assert_eq!(b.len(), 2, "nobody was evicted");
    }

    #[test]
    fn maps_are_capped_at_100k_keys() {
        assert_eq!(MAX_KEYS, 100_000);
        let b: TokenBuckets<u32> = TokenBuckets::new(5);
        let t0 = Instant::now();
        for k in 0..(MAX_KEYS as u32 + 10) {
            let _ = b.check_at(&k, t0);
        }
        assert_eq!(b.len(), MAX_KEYS);
    }

    #[test]
    fn ipv6_clients_share_their_64() {
        let a: IpAddr = "2001:db8:1:2:aaaa::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:ffff:1:2:3".parse().unwrap();
        let c: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert_eq!(ip_key(a), ip_key(b));
        assert_ne!(ip_key(a), ip_key(c));
        assert_eq!(ip_key(a), "2001:db8:1:2::/64");
        assert_eq!(ip_key("203.0.113.5".parse().unwrap()), "203.0.113.5");
        assert_eq!(ip_key("::ffff:203.0.113.5".parse().unwrap()), "203.0.113.5");
    }

    #[test]
    fn a_client_ip_can_take_only_its_share_of_creates() {
        assert_eq!(PER_IP_CREATES_PER_HOUR, 6);
        let l = RateLimiter::new(30, 120);
        let t0 = Instant::now();
        let ip = "203.0.113.7".to_string();
        for _ in 0..PER_IP_CREATES_PER_HOUR {
            l.per_ip_create.check_at(&ip, t0).unwrap();
        }
        assert!(l.per_ip_create.check_at(&ip, t0).is_err());
        assert!(l.per_ip_create.check_at(&"203.0.113.8".to_string(), t0).is_ok());
    }

    #[test]
    fn global_create_ceiling_defaults_to_30_an_hour() {
        let l = RateLimiter::new(30, 120);
        let t0 = Instant::now();
        for _ in 0..GLOBAL_CREATES_PER_HOUR {
            l.global_create.check_at(&(), t0).unwrap();
        }
        assert_eq!(GLOBAL_CREATES_PER_HOUR, 30);
        assert!(l.global_create.check_at(&(), t0).is_err());
    }
}
