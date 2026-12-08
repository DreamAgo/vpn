//! Leader election for the cluster's default gateway.
//!
//! The controller is the only decision maker: remote gateways never promote
//! themselves, and a gateway cut off from the controller loses its forwarding
//! leases within `LEASE_MS`. The election therefore cannot produce two
//! simultaneous leaders; it only decides which healthy gateway serves devices
//! that are not explicitly granted another one.
//!
//! This module is pure state + decisions so every rule can be unit tested with
//! synthetic clocks. IO (UDP probes, the database transaction) lives in
//! `cluster.rs`.

use std::{
    collections::BTreeMap,
    net::SocketAddr,
    time::{Duration, Instant},
};

use rand::RngCore;
use serde::{Deserialize, Serialize};
use tokio::{
    net::{lookup_host, UdpSocket},
    time::timeout,
};

pub const SETTINGS_KEY: &str = "cluster_election_v1";
/// The cluster maintenance loop observes every gateway on this cadence.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(2);
/// Consecutive failed checks before a healthy gateway is considered down.
pub const DOWN_AFTER: u32 = 3;
/// Consecutive successful checks before a failed gateway is eligible again.
pub const UP_AFTER: u32 = 5;
/// Remote agents need time to resync after a controller restart.
pub const STARTUP_GRACE: Duration = Duration::from_secs(45);
/// A new leader keeps its role at least this long unless it fails.
pub const MIN_HOLD: Duration = Duration::from_secs(60);
/// A recovered higher-priority gateway must stay healthy this long before failback.
pub const FAILBACK_STABLE: Duration = Duration::from_secs(120);
pub const DEFAULT_PRIORITY: u16 = 100;
pub const MAX_PRIORITY: u16 = 1000;

const PROBE_MAGIC: &[u8; 8] = b"YILIAN01";
const PROBE_ATTEMPTS: usize = 3;
const PROBE_TIMEOUT: Duration = Duration::from_millis(300);
const PROBE_BUDGET: Duration = Duration::from_millis(1500);

/// Persisted in `system_config` under [`SETTINGS_KEY`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub enabled: bool,
    /// Return to a strictly higher-priority gateway once it is stable again.
    pub failback: bool,
    /// Also require the gateway's public UDP probe to answer the controller.
    pub udp_probe: bool,
    /// Missing gateways use [`DEFAULT_PRIORITY`]; 0 excludes a gateway from
    /// automatic election.
    pub priorities: BTreeMap<String, u16>,
    /// Set by a manual switch while election is enabled. Suppresses failback
    /// until this gateway fails or an administrator resumes automatic mode.
    pub manual_leader: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            failback: true,
            udp_probe: true,
            priorities: BTreeMap::new(),
            manual_leader: None,
        }
    }
}

impl Settings {
    pub fn priority(&self, id: &str) -> u16 {
        self.priorities.get(id).copied().unwrap_or(DEFAULT_PRIORITY)
    }

    /// Drop references to gateways that are no longer configured.
    pub fn retain_known(&mut self, known: impl Fn(&str) -> bool) {
        self.priorities.retain(|id, _| known(id));
        if self.manual_leader.as_deref().is_some_and(|id| !known(id)) {
            self.manual_leader = None;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    LeaderDown,
    Failback,
    Manual,
}

impl Reason {
    pub fn audit_action(self) -> &'static str {
        match self {
            Self::LeaderDown => "cluster.failover",
            Self::Failback => "cluster.failback",
            Self::Manual => "cluster.default.update",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Switch {
    pub to: String,
    pub reason: Reason,
}

#[derive(Debug, Clone, Serialize)]
pub struct Event {
    pub at: i64,
    pub from: String,
    pub to: String,
    pub reason: Reason,
}

/// Latest raw inputs, kept only for the admin view.
#[derive(Debug, Clone, Copy, Default)]
pub struct Observation {
    pub ready: bool,
    /// `None` when the gateway was not probed (built-in or probing disabled).
    pub probe: Option<bool>,
}

impl Observation {
    pub fn ok(self) -> bool {
        self.ready && self.probe != Some(false)
    }
}

#[derive(Debug, Clone)]
struct Health {
    up: bool,
    oks: u32,
    fails: u32,
    up_since: Option<Instant>,
    changed_at_ms: i64,
    last: Observation,
}

impl Health {
    /// Before the first evidence a gateway is presumed healthy, so a controller
    /// restart alone never moves the leader (see [`STARTUP_GRACE`]).
    fn new(now: Instant) -> Self {
        Self {
            up: true,
            oks: 0,
            fails: 0,
            up_since: Some(now),
            changed_at_ms: wall_ms(),
            last: Observation {
                ready: true,
                probe: None,
            },
        }
    }

    fn observe(&mut self, observation: Observation, now: Instant) -> bool {
        self.last = observation;
        if observation.ok() {
            self.fails = 0;
            self.oks = self.oks.saturating_add(1);
            if !self.up && self.oks >= UP_AFTER {
                self.up = true;
                self.up_since = Some(now);
                self.changed_at_ms = wall_ms();
                return true;
            }
        } else {
            self.oks = 0;
            self.fails = self.fails.saturating_add(1);
            if self.up && self.fails >= DOWN_AFTER {
                self.up = false;
                self.up_since = None;
                self.changed_at_ms = wall_ms();
                return true;
            }
        }
        false
    }
}

fn wall_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub struct Election {
    pub settings: Settings,
    health: BTreeMap<String, Health>,
    started: Instant,
    last_switch: Instant,
    last_event: Option<Event>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NodeStatus {
    pub id: String,
    pub priority: u16,
    pub healthy: bool,
    pub ready: bool,
    pub probe_ok: Option<bool>,
    pub changed_at: i64,
}

impl Election {
    pub fn new(settings: Settings, ids: impl IntoIterator<Item = String>, now: Instant) -> Self {
        Self {
            settings,
            health: ids.into_iter().map(|id| (id, Health::new(now))).collect(),
            started: now,
            last_switch: now,
            last_event: None,
        }
    }

    /// Returns true when the gateway's up/down state changed.
    pub fn observe(&mut self, id: &str, observation: Observation, now: Instant) -> bool {
        self.health
            .get_mut(id)
            .is_some_and(|health| health.observe(observation, now))
    }

    pub fn healthy(&self, id: &str) -> bool {
        self.health.get(id).is_some_and(|health| health.up)
    }

    pub fn deciding(&self, now: Instant) -> bool {
        self.settings.enabled && now.saturating_duration_since(self.started) >= STARTUP_GRACE
    }

    /// Highest priority first, then the lexicographically smallest stable ID.
    fn best(&self) -> Option<&str> {
        self.health
            .iter()
            .filter(|(id, health)| health.up && self.settings.priority(id) > 0)
            .max_by(|(a, _), (b, _)| {
                self.settings
                    .priority(a)
                    .cmp(&self.settings.priority(b))
                    .then_with(|| b.cmp(a))
            })
            .map(|(id, _)| id.as_str())
    }

    pub fn decide(&self, current: &str, now: Instant) -> Option<Switch> {
        if !self.deciding(now) {
            return None;
        }
        let best = self.best();
        if !self.healthy(current) {
            // Without a healthy replacement keep the current value: moving
            // devices to another dead gateway only adds churn.
            return best.map(|id| Switch {
                to: id.to_owned(),
                reason: Reason::LeaderDown,
            });
        }
        if !self.settings.failback || self.settings.manual_leader.as_deref() == Some(current) {
            return None;
        }
        let best = best?;
        let stable = self.health[best]
            .up_since
            .is_some_and(|since| now.saturating_duration_since(since) >= FAILBACK_STABLE);
        (self.settings.priority(best) > self.settings.priority(current)
            && stable
            && now.saturating_duration_since(self.last_switch) >= MIN_HOLD)
            .then(|| Switch {
                to: best.to_owned(),
                reason: Reason::Failback,
            })
    }

    pub fn switched(&mut self, from: &str, to: &str, reason: Reason, now: Instant) {
        self.last_switch = now;
        self.last_event = Some(Event {
            at: wall_ms(),
            from: from.to_owned(),
            to: to.to_owned(),
            reason,
        });
    }

    pub fn last_event(&self) -> Option<&Event> {
        self.last_event.as_ref()
    }

    pub fn nodes(&self) -> Vec<NodeStatus> {
        self.health
            .iter()
            .map(|(id, health)| NodeStatus {
                id: id.clone(),
                priority: self.settings.priority(id),
                healthy: health.up,
                ready: health.last.ready,
                probe_ok: health.last.probe,
                changed_at: health.changed_at_ms,
            })
            .collect()
    }
}

/// Probe a gateway's public UDP echo with the same wire format clients use.
/// Remote agents only answer while they hold a fresh lease snapshot, so a
/// reply proves both the public ingress path and the agent's readiness.
pub async fn probe(endpoint: String) -> bool {
    timeout(PROBE_BUDGET, async {
        for addr in lookup_host(endpoint).await.ok()?.take(2) {
            if probe_address(addr).await {
                return Some(true);
            }
        }
        Some(false)
    })
    .await
    .ok()
    .flatten()
    .unwrap_or(false)
}

async fn probe_address(addr: SocketAddr) -> bool {
    let bind = if addr.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let Ok(socket) = UdpSocket::bind(bind).await else {
        return false;
    };
    if socket.connect(addr).await.is_err() {
        return false;
    }
    for _ in 0..PROBE_ATTEMPTS {
        let mut request = [0; 24];
        request[..8].copy_from_slice(PROBE_MAGIC);
        rand::rngs::OsRng.fill_bytes(&mut request[8..]);
        if socket.send(&request).await.is_err() {
            continue;
        }
        let matched = timeout(PROBE_TIMEOUT, async {
            let mut response = [0; 25];
            while let Ok(len) = socket.recv(&mut response).await {
                if response[..len] == request {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        if matched {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: Observation = Observation {
        ready: true,
        probe: Some(true),
    };
    const LOST: Observation = Observation {
        ready: false,
        probe: Some(false),
    };

    struct Clock {
        start: Instant,
        now: Instant,
    }

    impl Clock {
        fn new() -> Self {
            let start = Instant::now();
            Self { start, now: start }
        }
        fn after_grace(&mut self) -> Instant {
            self.now = self.start + STARTUP_GRACE;
            self.now
        }
        fn tick(&mut self) -> Instant {
            self.now += CHECK_INTERVAL;
            self.now
        }
        fn advance(&mut self, by: Duration) -> Instant {
            self.now += by;
            self.now
        }
    }

    fn election(priorities: &[(&str, u16)], clock: &Clock) -> Election {
        let settings = Settings {
            enabled: true,
            priorities: priorities
                .iter()
                .map(|(id, priority)| ((*id).to_owned(), *priority))
                .collect(),
            ..Settings::default()
        };
        Election::new(
            settings,
            ["east", "local", "node43"].map(String::from),
            clock.start,
        )
    }

    fn observe_all(election: &mut Election, now: Instant, down: &[&str]) {
        for id in ["east", "local", "node43"] {
            let observation = if down.contains(&id) { LOST } else { OK };
            election.observe(id, observation, now);
        }
    }

    /// Apply the decision like the controller does.
    fn step(election: &mut Election, current: &mut String, now: Instant) -> Option<Switch> {
        let switch = election.decide(current, now)?;
        if switch.reason == Reason::LeaderDown
            && election.settings.manual_leader.as_deref() == Some(current.as_str())
        {
            election.settings.manual_leader = None;
        }
        election.switched(current, &switch.to, switch.reason, now);
        current.clone_from(&switch.to);
        Some(switch)
    }

    #[test]
    fn best_is_highest_priority_then_smallest_id() {
        let clock = Clock::new();
        assert_eq!(election(&[], &clock).best(), Some("east"));
        let weighted = election(&[("node43", 300), ("local", 300)], &clock);
        assert_eq!(weighted.best(), Some("local"));
        let excluded = election(&[("east", 0), ("local", 0), ("node43", 0)], &clock);
        assert_eq!(excluded.best(), None);
    }

    #[test]
    fn disabled_or_starting_controller_never_switches() {
        let mut clock = Clock::new();
        let mut election = election(&[], &clock);
        for _ in 0..DOWN_AFTER {
            observe_all(&mut election, clock.tick(), &["east"]);
        }
        assert!(!election.healthy("east"));
        assert_eq!(election.decide("east", clock.now), None, "startup grace");
        let now = clock.after_grace();
        election.settings.enabled = false;
        assert_eq!(election.decide("east", now), None, "disabled");
        election.settings.enabled = true;
        assert_eq!(
            election.decide("east", now).map(|switch| switch.to),
            Some("local".into())
        );
    }

    #[test]
    fn leader_failure_needs_consecutive_misses() {
        let mut clock = Clock::new();
        let mut election = election(&[("east", 200)], &clock);
        let mut current = "east".to_owned();
        clock.after_grace();
        // Isolated misses (packet loss) never accumulate.
        for _ in 0..10 {
            observe_all(&mut election, clock.tick(), &["east"]);
            observe_all(&mut election, clock.tick(), &[]);
            assert_eq!(step(&mut election, &mut current, clock.now), None);
        }
        let failed_at = clock.now;
        for round in 1..=DOWN_AFTER {
            observe_all(&mut election, clock.tick(), &["east"]);
            let switch = step(&mut election, &mut current, clock.now);
            if round < DOWN_AFTER {
                assert_eq!(switch, None);
            } else {
                assert_eq!(
                    switch,
                    Some(Switch {
                        to: "local".into(),
                        reason: Reason::LeaderDown
                    })
                );
            }
        }
        assert!(clock.now - failed_at <= CHECK_INTERVAL * DOWN_AFTER);
        assert_eq!(election.last_event().unwrap().from, "east");
    }

    #[test]
    fn no_healthy_replacement_keeps_current_leader() {
        let mut clock = Clock::new();
        let mut election = election(&[("local", 0)], &clock);
        let mut current = "east".to_owned();
        clock.after_grace();
        for _ in 0..DOWN_AFTER {
            observe_all(&mut election, clock.tick(), &["east", "node43"]);
        }
        assert_eq!(step(&mut election, &mut current, clock.now), None);
        assert_eq!(current, "east");
        // As soon as any eligible gateway is healthy again, it takes over.
        for _ in 0..UP_AFTER {
            observe_all(&mut election, clock.tick(), &["east"]);
        }
        assert_eq!(
            step(&mut election, &mut current, clock.now).unwrap().to,
            "node43"
        );
    }

    #[test]
    fn recovered_primary_fails_back_only_after_stability_and_hold() {
        let mut clock = Clock::new();
        let mut election = election(&[("east", 200), ("local", 100), ("node43", 50)], &clock);
        let mut current = "east".to_owned();
        clock.after_grace();
        for _ in 0..DOWN_AFTER {
            observe_all(&mut election, clock.tick(), &["east"]);
        }
        assert_eq!(
            step(&mut election, &mut current, clock.now).unwrap().to,
            "local"
        );
        let switched_at = clock.now;

        // A flapping primary never becomes eligible.
        for _ in 0..20 {
            for _ in 0..UP_AFTER - 1 {
                observe_all(&mut election, clock.tick(), &[]);
            }
            observe_all(&mut election, clock.tick(), &["east"]);
            assert!(!election.healthy("east"));
            assert_eq!(step(&mut election, &mut current, clock.now), None);
        }

        for _ in 0..UP_AFTER {
            observe_all(&mut election, clock.tick(), &[]);
        }
        assert!(election.healthy("east"));
        let recovered_at = clock.now;
        while clock.now - recovered_at < FAILBACK_STABLE {
            assert_eq!(step(&mut election, &mut current, clock.now), None);
            observe_all(&mut election, clock.tick(), &[]);
        }
        assert!(clock.now - switched_at >= MIN_HOLD);
        assert_eq!(
            step(&mut election, &mut current, clock.now),
            Some(Switch {
                to: "east".into(),
                reason: Reason::Failback
            })
        );
        // Equal or lower priority never preempts.
        for _ in 0..200 {
            observe_all(&mut election, clock.tick(), &[]);
            assert_eq!(step(&mut election, &mut current, clock.now), None);
        }
    }

    #[test]
    fn failback_respects_minimum_hold_and_can_be_disabled() {
        let mut clock = Clock::new();
        let mut election = election(&[("east", 200)], &clock);
        let mut current = "local".to_owned();
        clock.after_grace();
        observe_all(&mut election, clock.tick(), &[]);
        // East has been healthy since start (> FAILBACK_STABLE) but the
        // leader was only elected now.
        clock.advance(FAILBACK_STABLE);
        election.switched("east", "local", Reason::Manual, clock.now);
        assert_eq!(election.decide(&current, clock.now), None);
        clock.advance(MIN_HOLD);
        election.settings.failback = false;
        assert_eq!(election.decide(&current, clock.now), None);
        election.settings.failback = true;
        assert_eq!(
            step(&mut election, &mut current, clock.now).unwrap().reason,
            Reason::Failback
        );
    }

    #[test]
    fn manual_leader_suppresses_failback_until_it_fails() {
        let mut clock = Clock::new();
        let mut election = election(&[("east", 200), ("node43", 150)], &clock);
        let mut current = "local".to_owned();
        election.settings.manual_leader = Some("local".into());
        clock.after_grace();
        clock.advance(FAILBACK_STABLE + MIN_HOLD);
        observe_all(&mut election, clock.tick(), &[]);
        assert_eq!(step(&mut election, &mut current, clock.now), None);
        for _ in 0..DOWN_AFTER {
            observe_all(&mut election, clock.tick(), &["local"]);
        }
        assert_eq!(
            step(&mut election, &mut current, clock.now).unwrap().to,
            "east"
        );
        assert_eq!(election.settings.manual_leader, None);
    }

    #[test]
    fn partitioned_controller_falls_back_to_builtin_and_back() {
        // The controller loses every transit link: remote agents stop syncing
        // and their probes stop answering. Only the built-in gateway remains.
        let mut clock = Clock::new();
        let mut election = election(&[("east", 200), ("node43", 150)], &clock);
        let mut current = "east".to_owned();
        clock.after_grace();
        for _ in 0..DOWN_AFTER {
            observe_all(&mut election, clock.tick(), &["east", "node43"]);
        }
        assert_eq!(
            step(&mut election, &mut current, clock.now).unwrap().to,
            "local"
        );
        // Partition heals: both recover; the highest priority wins exactly once.
        let mut moves = Vec::new();
        for _ in 0..200 {
            observe_all(&mut election, clock.tick(), &[]);
            if let Some(switch) = step(&mut election, &mut current, clock.now) {
                moves.push(switch.to);
            }
        }
        assert_eq!(moves, ["east"]);
    }

    #[test]
    fn missing_probe_only_uses_readiness() {
        let ready_only = Observation {
            ready: true,
            probe: None,
        };
        assert!(ready_only.ok());
        assert!(!Observation {
            ready: true,
            probe: Some(false)
        }
        .ok());
        assert!(!Observation {
            ready: false,
            probe: Some(true)
        }
        .ok());
    }

    #[test]
    fn settings_drop_unknown_gateways() {
        let mut settings = Settings {
            priorities: [("gone".into(), 5), ("east".into(), 7)].into(),
            manual_leader: Some("gone".into()),
            ..Settings::default()
        };
        settings.retain_known(|id| id == "east");
        assert_eq!(settings.priorities.len(), 1);
        assert_eq!(settings.manual_leader, None);
        let parsed: Settings = serde_json::from_str("{\"enabled\":true}").unwrap();
        assert!(parsed.enabled && parsed.failback && parsed.udp_probe);
    }

    #[tokio::test]
    async fn probe_matches_the_gateway_echo() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap().to_string();
        let (ready, receive) = tokio::sync::watch::channel(None);
        let task = tokio::spawn(crate::cluster_gateway::run_probe(socket, Some(receive)));
        assert!(
            !probe(addr.clone()).await,
            "agent without lease stays silent"
        );
        ready.send_replace(Some(tokio::time::Instant::now() + Duration::from_secs(5)));
        assert!(probe(addr).await);
        task.abort();
    }
}
