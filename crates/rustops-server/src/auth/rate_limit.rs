use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::HeaderMap;

pub const DEFAULT_RATE_LIMIT_WINDOW: Duration = Duration::from_secs(300);
pub const DEFAULT_MAX_ATTEMPTS: usize = 5;
pub const DEFAULT_MAX_TRACKED_KEYS: usize = 10_000;

pub fn extract_client_ip(peer: IpAddr, headers: &HeaderMap, trusted_proxies: &[IpAddr]) -> IpAddr {
    if !trusted_proxies.contains(&peer) {
        return peer;
    }

    let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) else {
        return peer;
    };

    let mut parsed_ips = Vec::new();
    for part in xff.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(ip) = trimmed.parse::<IpAddr>() else {
            return peer;
        };
        parsed_ips.push(ip);
    }

    if parsed_ips.is_empty() {
        return peer;
    }

    for &ip in parsed_ips.iter().rev() {
        if !trusted_proxies.contains(&ip) {
            return ip;
        }
    }

    parsed_ips[0]
}

#[derive(Debug)]
struct LimiterMap<K> {
    entries: HashMap<K, VecDeque<Instant>>,
    window: Duration,
    max_attempts: usize,
    max_keys: usize,
}

impl<K: Eq + Hash + Clone> LimiterMap<K> {
    fn new(window: Duration, max_attempts: usize, max_keys: usize) -> Self {
        Self {
            entries: HashMap::new(),
            window,
            max_attempts,
            max_keys: max_keys.max(1),
        }
    }

    fn prune_queue(queue: &mut VecDeque<Instant>, now: Instant, window: Duration) {
        while let Some(&front) = queue.front() {
            if now.saturating_duration_since(front) >= window {
                queue.pop_front();
            } else {
                break;
            }
        }
    }

    fn check_limit(&mut self, key: &K, now: Instant) -> Option<Duration> {
        let queue = self.entries.get_mut(key)?;
        Self::prune_queue(queue, now, self.window);
        if queue.is_empty() {
            self.entries.remove(key);
            return None;
        }
        if queue.len() >= self.max_attempts {
            let oldest = *queue.front()?;
            let elapsed = now.saturating_duration_since(oldest);
            let retry_after = self.window.saturating_sub(elapsed);
            return Some(retry_after.max(Duration::from_millis(1)));
        }
        None
    }

    fn record(&mut self, key: K, now: Instant) {
        if !self.entries.contains_key(&key) && self.entries.len() >= self.max_keys {
            self.prune_all(now);
            while self.entries.len() >= self.max_keys {
                self.evict_oldest();
            }
        }

        let queue = self.entries.entry(key).or_default();
        Self::prune_queue(queue, now, self.window);
        queue.push_back(now);
    }

    fn prune_all(&mut self, now: Instant) {
        let window = self.window;
        self.entries.retain(|_, queue| {
            Self::prune_queue(queue, now, window);
            !queue.is_empty()
        });
    }

    fn evict_oldest(&mut self)
    where
        K: Clone,
    {
        let oldest_key = self
            .entries
            .iter()
            .min_by_key(|(_, queue)| queue.back().copied())
            .map(|(k, _)| k.clone());
        if let Some(key) = oldest_key {
            self.entries.remove(&key);
        }
    }
}

#[derive(Debug)]
struct LimiterInner {
    ips: LimiterMap<IpAddr>,
    usernames: LimiterMap<String>,
}

#[derive(Debug)]
pub struct LoginRateLimiter {
    inner: Mutex<LimiterInner>,
}

impl Default for LoginRateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl LoginRateLimiter {
    pub fn new() -> Self {
        Self::with_limits(
            DEFAULT_RATE_LIMIT_WINDOW,
            DEFAULT_MAX_ATTEMPTS,
            DEFAULT_MAX_TRACKED_KEYS,
        )
    }

    pub fn with_limits(window: Duration, max_attempts: usize, max_keys: usize) -> Self {
        Self {
            inner: Mutex::new(LimiterInner {
                ips: LimiterMap::new(window, max_attempts, max_keys),
                usernames: LimiterMap::new(window, max_attempts, max_keys),
            }),
        }
    }

    pub fn check(&self, ip: IpAddr, username: &str, now: Instant) -> Result<(), Duration> {
        let mut guard = self.inner.lock().expect("rate limiter mutex poisoned");
        let ip_retry = guard.ips.check_limit(&ip, now);
        let user_retry = guard.usernames.check_limit(&username.to_owned(), now);

        match (ip_retry, user_retry) {
            (Some(a), Some(b)) => Err(a.max(b)),
            (Some(a), None) | (None, Some(a)) => Err(a),
            (None, None) => Ok(()),
        }
    }

    pub fn record_failure(&self, ip: IpAddr, username: &str, now: Instant) {
        let mut guard = self.inner.lock().expect("rate limiter mutex poisoned");
        guard.ips.record(ip, now);
        guard.usernames.record(username.to_owned(), now);
    }

    pub fn check_and_record(
        &self,
        ip: IpAddr,
        username: &str,
        now: Instant,
    ) -> Result<(), Duration> {
        let mut guard = self.inner.lock().expect("rate limiter mutex poisoned");
        let ip_retry = guard.ips.check_limit(&ip, now);
        let user_retry = guard.usernames.check_limit(&username.to_owned(), now);

        match (ip_retry, user_retry) {
            (Some(a), Some(b)) => return Err(a.max(b)),
            (Some(a), None) | (None, Some(a)) => return Err(a),
            (None, None) => {}
        }

        guard.ips.record(ip, now);
        guard.usernames.record(username.to_owned(), now);
        Ok(())
    }

    pub fn clear_username(&self, username: &str) {
        let mut guard = self.inner.lock().expect("rate limiter mutex poisoned");
        guard.usernames.entries.remove(username);
    }

    pub fn tracked_counts(&self) -> (usize, usize) {
        let guard = self.inner.lock().expect("rate limiter mutex poisoned");
        (guard.ips.entries.len(), guard.usernames.entries.len())
    }
}
