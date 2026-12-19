//! The small in-memory state books: `InviteBook` (mesh/invite.ts), `PairBook` (mesh/pairlink.ts)
//! and `ReplayGuard` (mesh/envelope.ts). Same limits, same results, same order of checks.

use crate::mesh::{join_proof, pair_proof, Addr, Invite, PairLink};
use base64::Engine as _;
use ring::rand::{SecureRandom, SystemRandom};
use std::collections::{HashMap, HashSet, VecDeque};

pub const INVITE_TTL_MS: u64 = 300_000;
pub const INVITE_GROUP_TTL_MS: u64 = 900_000;
pub const INVITE_GROUP_USES: u32 = 20;
pub const INVITE_MAX_ATTEMPTS: u32 = 5;
pub const PAIR_TTL_MS: u64 = 600_000;
pub const PAIR_MAX_ATTEMPTS: u32 = 5;
const SECRET_BYTES: usize = 16;

pub type Clock = Box<dyn Fn() -> u64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Box::new(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64)
}

fn secret() -> Vec<u8> {
    let mut s = vec![0u8; SECRET_BYTES];
    SystemRandom::new().fill(&mut s).expect("randomness");
    s
}

/// Constant-time comparison of a base64 proof with the expected one.
fn proof_ok(want_b64: &str, got_b64: &str) -> bool {
    let want = base64::engine::general_purpose::STANDARD.decode(want_b64).unwrap_or_default();
    // Buffer.from(x, 'base64') is lenient: it skips what is not base64; a malformed proof just fails
    let got = base64::engine::general_purpose::STANDARD.decode(got_b64).unwrap_or_default();
    got.len() == want.len() && got.iter().zip(&want).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Consume {
    Ok,
    Expired,
    Used,
    BadProof,
    Unknown,
    Burned,
}

impl Consume {
    pub fn as_str(self) -> &'static str {
        match self {
            Consume::Ok => "ok",
            Consume::Expired => "expired",
            Consume::Used => "used",
            Consume::BadProof => "bad-proof",
            Consume::Unknown => "unknown",
            Consume::Burned => "burned",
        }
    }
}

struct InviteEntry {
    invite: Invite,
    attempts: u32,
    used: bool,
    max_uses: u32,
    joined: HashSet<String>,
}

fn clamp_uses(n: f64) -> u32 {
    if n.fract() == 0.0 && n.is_finite() {
        n.clamp(1.0, INVITE_GROUP_USES as f64) as u32
    } else {
        1
    }
}

/// Invites this device enforces; one live invite per inviter (a new one replaces the previous).
pub struct InviteBook {
    now: Clock,
    by_inviter: HashMap<String, InviteEntry>,
}

impl InviteBook {
    pub fn new(now: Clock) -> InviteBook {
        InviteBook { now, by_inviter: HashMap::new() }
    }

    /// `max_uses` > 1: a group invite (up to 20 devices, 15 minutes).
    pub fn create(&mut self, inviter: &str, mesh: &str, lan: &[Addr], hub_urls: &[String], max_uses: f64) -> Invite {
        let uses = clamp_uses(max_uses);
        let ttl = if uses > 1 { INVITE_GROUP_TTL_MS } else { INVITE_TTL_MS };
        let invite = Invite { secret: secret(), inviter: inviter.into(), mesh: mesh.into(), lan: lan.to_vec(), hub_urls: hub_urls.to_vec(), expires_at: (self.now)() + ttl };
        self.by_inviter.insert(inviter.into(), InviteEntry { invite: invite.clone(), attempts: 0, used: false, max_uses: uses, joined: HashSet::new() });
        invite
    }

    /// Adopts an invite made elsewhere; it expires `ttl_ms` from now (capped). Registering a secret
    /// already held changes nothing, so a used or expired invite never comes back.
    pub fn register(&mut self, i: &Invite, ttl_ms: f64, max_uses: f64) -> anyhow::Result<()> {
        if i.secret.len() != SECRET_BYTES {
            anyhow::bail!("invalid invite: secret");
        }
        if self.by_inviter.get(&i.inviter).is_some_and(|c| c.invite.secret == i.secret) {
            return Ok(());
        }
        let uses = clamp_uses(max_uses);
        let cap = if uses > 1 { INVITE_GROUP_TTL_MS } else { INVITE_TTL_MS } as f64;
        let ttl = if ttl_ms.is_finite() { ttl_ms.clamp(0.0, cap) } else { 0.0 };
        let mut invite = i.clone();
        invite.expires_at = (self.now)() + ttl as u64;
        self.by_inviter.insert(i.inviter.clone(), InviteEntry { invite, attempts: 0, used: false, max_uses: uses, joined: HashSet::new() });
        Ok(())
    }

    /// Burns the inviter's live single-use invite (redeemed elsewhere).
    pub fn mark_used(&mut self, inviter: &str) -> bool {
        match self.by_inviter.get_mut(inviter) {
            Some(e) if e.max_uses <= 1 => {
                e.used = true;
                true
            }
            _ => false,
        }
    }

    pub fn consume(&mut self, new_id: &str, inviter: &str, proof: &str) -> Consume {
        let now = (self.now)();
        let Some(e) = self.by_inviter.get_mut(inviter) else { return Consume::Unknown };
        if e.used {
            return Consume::Used;
        }
        if e.attempts >= INVITE_MAX_ATTEMPTS {
            return Consume::Burned;
        }
        if now > e.invite.expires_at {
            return Consume::Expired;
        }
        if !proof_ok(&join_proof(&e.invite.secret, new_id, inviter), proof) {
            e.attempts += 1;
            return Consume::BadProof;
        }
        e.joined.insert(new_id.into());
        if e.joined.len() as u32 >= e.max_uses {
            e.used = true;
        }
        Consume::Ok
    }
}

struct PairEntry {
    link: PairLink,
    attempts: u32,
    used_by: Option<String>,
}

/// The one live pair link of this device; a new one replaces it.
pub struct PairBook {
    now: Clock,
    cur: Option<PairEntry>,
}

impl PairBook {
    pub fn new(now: Clock) -> PairBook {
        PairBook { now, cur: None }
    }

    pub fn create(&mut self, owner: &str, alias: &str, lan: &[Addr]) -> PairLink {
        let link = PairLink { secret: secret(), owner: owner.into(), alias: alias.into(), lan: lan.to_vec(), expires_at: (self.now)() + PAIR_TTL_MS };
        self.cur = Some(PairEntry { link: link.clone(), attempts: 0, used_by: None });
        link
    }

    pub fn clear(&mut self) {
        self.cur = None;
    }

    pub fn current(&self) -> Option<&PairLink> {
        let now = (self.now)();
        self.cur.as_ref().filter(|e| e.used_by.is_none() && now <= e.link.expires_at).map(|e| &e.link)
    }

    pub fn consume(&mut self, phone_id: &str, owner: &str, proof: &str) -> Consume {
        let now = (self.now)();
        let Some(e) = self.cur.as_mut().filter(|e| e.link.owner == owner) else { return Consume::Unknown };
        if e.used_by.as_deref().is_some_and(|u| u != phone_id) {
            return Consume::Used;
        }
        if e.attempts >= PAIR_MAX_ATTEMPTS {
            return Consume::Burned;
        }
        if now > e.link.expires_at {
            return Consume::Expired;
        }
        if !proof_ok(&pair_proof(&e.link.secret, phone_id, owner), proof) {
            e.attempts += 1;
            return Consume::BadProof;
        }
        e.used_by = Some(phone_id.into());
        Consume::Ok
    }
}

/// Remembers envelope ids for `ttl_ms` (at most `max`, oldest evicted first).
pub struct ReplayGuard {
    seen: HashMap<String, u64>,
    order: VecDeque<(String, u64)>,
    max: usize,
    ttl_ms: u64,
    now: Clock,
}

impl ReplayGuard {
    pub fn new(max: usize, ttl_ms: u64, now: Clock) -> ReplayGuard {
        ReplayGuard { seen: HashMap::new(), order: VecDeque::new(), max, ttl_ms, now }
    }

    pub fn size(&self) -> usize {
        self.seen.len()
    }

    /// True if `id` was seen within the TTL; otherwise records it and returns false.
    pub fn seen(&mut self, id: &str) -> bool {
        let now = (self.now)();
        // `order` may hold stale entries for re-inserted ids: an entry counts only if it is the live one
        while let Some((k, t)) = self.order.front() {
            let live = self.seen.get(k) == Some(t);
            if live && now.saturating_sub(*t) <= self.ttl_ms {
                break;
            }
            if live {
                self.seen.remove(k);
            }
            self.order.pop_front();
        }
        if let Some(t) = self.seen.get(id) {
            if now.saturating_sub(*t) <= self.ttl_ms {
                return true;
            }
        }
        self.seen.insert(id.into(), now);
        self.order.push_back((id.into(), now));
        while self.seen.len() > self.max {
            let Some((k, t)) = self.order.pop_front() else { break };
            if self.seen.get(&k) == Some(&t) {
                self.seen.remove(&k);
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    fn clock() -> (Arc<AtomicU64>, Clock) {
        let t = Arc::new(AtomicU64::new(1_000_000));
        let c = t.clone();
        (t, Box::new(move || c.load(Ordering::SeqCst)))
    }

    #[test]
    fn invite_book() {
        let (t, c) = clock();
        let mut b = InviteBook::new(c);
        let inv = b.create("aa", "mm", &[], &[], 1.0);
        assert_eq!(b.consume("n1", "zz", "x"), Consume::Unknown);
        for _ in 0..5 {
            assert_eq!(b.consume("n1", "aa", "AAAA"), Consume::BadProof);
        }
        assert_eq!(b.consume("n1", "aa", &join_proof(&inv.secret, "n1", "aa")), Consume::Burned);
        let inv = b.create("aa", "mm", &[], &[], 1.0);
        let p = join_proof(&inv.secret, "n1", "aa");
        t.fetch_add(INVITE_TTL_MS + 1, Ordering::SeqCst);
        assert_eq!(b.consume("n1", "aa", &p), Consume::Expired);
        let inv = b.create("aa", "mm", &[], &[], 2.0);
        assert_eq!(b.consume("n1", "aa", &join_proof(&inv.secret, "n1", "aa")), Consume::Ok);
        assert_eq!(b.consume("n1", "aa", &join_proof(&inv.secret, "n1", "aa")), Consume::Ok);
        assert_eq!(b.consume("n2", "aa", &join_proof(&inv.secret, "n2", "aa")), Consume::Ok);
        assert_eq!(b.consume("n3", "aa", &join_proof(&inv.secret, "n3", "aa")), Consume::Used);
        assert!(!b.mark_used("aa"));
        b.register(&inv, 1e12, 1.0).unwrap(); // same secret: no change
        assert_eq!(b.consume("n3", "aa", &join_proof(&inv.secret, "n3", "aa")), Consume::Used);
    }

    #[test]
    fn pair_book() {
        let (t, c) = clock();
        let mut b = PairBook::new(c);
        let l = b.create("own", "Laptop", &[]);
        assert!(b.current().is_some());
        assert_eq!(b.consume("p1", "other", "x"), Consume::Unknown);
        assert_eq!(b.consume("p1", "own", &pair_proof(&l.secret, "p1", "own")), Consume::Ok);
        assert_eq!(b.consume("p1", "own", &pair_proof(&l.secret, "p1", "own")), Consume::Ok);
        assert_eq!(b.consume("p2", "own", &pair_proof(&l.secret, "p2", "own")), Consume::Used);
        assert!(b.current().is_none());
        let l = b.create("own", "Laptop", &[]);
        t.fetch_add(PAIR_TTL_MS + 1, Ordering::SeqCst);
        assert!(b.current().is_none());
        assert_eq!(b.consume("p1", "own", &pair_proof(&l.secret, "p1", "own")), Consume::Expired);
    }

    #[test]
    fn replay_guard() {
        let (t, c) = clock();
        let mut g = ReplayGuard::new(3, 100, c);
        assert!(!g.seen("a"));
        assert!(g.seen("a"));
        t.fetch_add(101, Ordering::SeqCst);
        assert!(!g.seen("a"));
        assert_eq!(g.size(), 1);
        assert!(!g.seen("b"));
        assert!(!g.seen("c"));
        assert!(!g.seen("d"));
        assert_eq!(g.size(), 3);
        assert!(!g.seen("a")); // evicted as the oldest
    }
}
