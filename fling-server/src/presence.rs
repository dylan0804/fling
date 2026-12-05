use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    time::{Duration, Instant},
};

pub type ConnId = u64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Joined(String),
    Left(String),
}

struct Peer {
    users: HashSet<String>,
    last_seen: Instant,
}

/// One replica's view of who is online: its own connections plus the last
/// snapshot it got from every other replica. A user is visible while at least
/// one replica claims them, so every mutation reports only what changed in
/// that union.
pub struct Directory<H> {
    local: HashMap<String, (ConnId, H)>,
    peers: HashMap<String, Peer>,
}

impl<H> Directory<H> {
    pub fn new() -> Self {
        Self {
            local: HashMap::new(),
            peers: HashMap::new(),
        }
    }

    pub fn visible(&self) -> BTreeSet<String> {
        self.local
            .keys()
            .chain(self.peers.values().flat_map(|peer| &peer.users))
            .cloned()
            .collect()
    }

    pub fn local_users(&self) -> Vec<String> {
        let mut users: Vec<_> = self.local.keys().cloned().collect();
        users.sort();
        users
    }

    pub fn peer_users(&self) -> BTreeMap<String, BTreeSet<String>> {
        self.peers
            .iter()
            .map(|(replica, peer)| (replica.clone(), peer.users.iter().cloned().collect()))
            .collect()
    }

    pub fn local_handles(&self) -> impl Iterator<Item = &H> {
        self.local.values().map(|(_, handle)| handle)
    }

    pub fn local(&self, nickname: &str) -> Option<&H> {
        self.local.get(nickname).map(|(_, handle)| handle)
    }

    pub fn register(&mut self, nickname: String, conn: ConnId, handle: H) -> Vec<Change> {
        self.mutate(|dir| {
            dir.local.insert(nickname, (conn, handle));
        })
    }

    /// Removes the user only if `conn` still owns the nickname. A client that
    /// reconnected to this replica must not be removed when its old socket
    /// finally closes.
    pub fn unregister(&mut self, nickname: &str, conn: ConnId) -> Vec<Change> {
        self.mutate(|dir| {
            if dir
                .local
                .get(nickname)
                .is_some_and(|(owner, _)| *owner == conn)
            {
                dir.local.remove(nickname);
            }
        })
    }

    /// Replaces everything known about `replica` with its latest snapshot.
    /// Applying the same snapshot twice changes nothing.
    pub fn apply_snapshot(
        &mut self,
        replica: &str,
        users: impl IntoIterator<Item = String>,
        now: Instant,
    ) -> Vec<Change> {
        self.mutate(|dir| {
            dir.peers.insert(
                replica.to_string(),
                Peer {
                    users: users.into_iter().collect(),
                    last_seen: now,
                },
            );
        })
    }

    /// Forgets every replica that has been silent for longer than `timeout`.
    pub fn expire_peers(&mut self, now: Instant, timeout: Duration) -> (Vec<String>, Vec<Change>) {
        let mut expired: Vec<String> = self
            .peers
            .iter()
            .filter(|(_, peer)| now.duration_since(peer.last_seen) > timeout)
            .map(|(replica, _)| replica.clone())
            .collect();
        expired.sort();

        let changes = self.mutate(|dir| {
            for replica in &expired {
                dir.peers.remove(replica);
            }
        });
        (expired, changes)
    }

    fn mutate(&mut self, f: impl FnOnce(&mut Self)) -> Vec<Change> {
        let before = self.visible();
        f(self);
        let after = self.visible();

        let left = before.difference(&after).cloned().map(Change::Left);
        let joined = after.difference(&before).cloned().map(Change::Joined);
        left.chain(joined).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(3);

    fn joined(nickname: &str) -> Change {
        Change::Joined(nickname.to_string())
    }

    fn left(nickname: &str) -> Change {
        Change::Left(nickname.to_string())
    }

    fn visible(dir: &Directory<()>) -> Vec<String> {
        dir.visible().into_iter().collect()
    }

    /// Delivers `from`'s current snapshot to `to`, as the backplane would.
    fn sync(from: (&str, &Directory<()>), to: &mut Directory<()>, now: Instant) -> Vec<Change> {
        to.apply_snapshot(from.0, from.1.local_users(), now)
    }

    #[test]
    fn users_on_different_replicas_see_each_other() {
        let now = Instant::now();
        let (mut a, mut b) = (Directory::new(), Directory::new());

        assert_eq!(a.register("alice".into(), 1, ()), [joined("alice")]);
        assert_eq!(b.register("bob".into(), 1, ()), [joined("bob")]);

        assert_eq!(sync(("a", &a), &mut b, now), [joined("alice")]);
        assert_eq!(sync(("b", &b), &mut a, now), [joined("bob")]);

        assert_eq!(visible(&a), ["alice", "bob"]);
        assert_eq!(visible(&b), ["alice", "bob"]);
    }

    #[test]
    fn a_repeated_snapshot_changes_nothing() {
        let now = Instant::now();
        let mut dir = Directory::<()>::new();

        assert_eq!(
            dir.apply_snapshot("b", ["bob".to_string()], now),
            [joined("bob")]
        );
        assert_eq!(dir.apply_snapshot("b", ["bob".to_string()], now), []);
    }

    #[test]
    fn a_user_leaving_another_replica_disappears_with_its_next_snapshot() {
        let now = Instant::now();
        let mut dir = Directory::<()>::new();

        dir.apply_snapshot("b", ["bob".to_string(), "carol".to_string()], now);

        assert_eq!(
            dir.apply_snapshot("b", ["carol".to_string()], now),
            [left("bob")]
        );
    }

    #[test]
    fn a_silent_replica_takes_its_users_with_it_and_a_live_one_stays() {
        let start = Instant::now();
        let mut dir = Directory::<()>::new();
        dir.register("alice".into(), 1, ());
        dir.apply_snapshot("silent", ["bob".to_string()], start);
        dir.apply_snapshot("live", ["carol".to_string()], start);

        dir.apply_snapshot("live", ["carol".to_string()], start + TIMEOUT);
        let (expired, changes) =
            dir.expire_peers(start + TIMEOUT + Duration::from_secs(1), TIMEOUT);

        assert_eq!(expired, ["silent"]);
        assert_eq!(changes, [left("bob")]);
        assert_eq!(visible(&dir), ["alice", "carol"]);
    }

    #[test]
    fn a_user_who_reconnects_elsewhere_survives_the_death_of_their_old_replica() {
        let start = Instant::now();
        let mut observer = Directory::<()>::new();
        observer.apply_snapshot("dead", ["bob".to_string()], start);

        let moved_at = start + Duration::from_secs(1);
        assert_eq!(
            observer.apply_snapshot("alive", ["bob".to_string()], moved_at),
            []
        );

        observer.apply_snapshot("alive", ["bob".to_string()], start + TIMEOUT);
        let (expired, changes) =
            observer.expire_peers(start + TIMEOUT + Duration::from_secs(1), TIMEOUT);

        assert_eq!(expired, ["dead"]);
        assert_eq!(changes, []);
        assert_eq!(visible(&observer), ["bob"]);
    }

    #[test]
    fn a_user_who_reconnects_to_this_replica_survives_the_death_of_their_old_replica() {
        let start = Instant::now();
        let mut dir = Directory::new();
        dir.apply_snapshot("dead", ["bob".to_string()], start);

        assert_eq!(dir.register("bob".into(), 1, ()), []);
        let (_, changes) = dir.expire_peers(start + TIMEOUT * 2, TIMEOUT);

        assert_eq!(changes, []);
        assert_eq!(dir.local_users(), ["bob"]);
    }

    #[test]
    fn a_stale_connection_cannot_unregister_its_replacement() {
        let mut dir = Directory::new();
        dir.register("bob".into(), 1, ());
        dir.register("bob".into(), 2, ());

        assert_eq!(dir.unregister("bob", 1), []);
        assert_eq!(visible(&dir), ["bob"]);

        assert_eq!(dir.unregister("bob", 2), [left("bob")]);
    }

    #[test]
    fn a_restarted_replica_replaces_its_old_users_with_an_empty_snapshot() {
        let now = Instant::now();
        let mut dir = Directory::<()>::new();
        dir.apply_snapshot("b", ["bob".to_string()], now);

        assert_eq!(dir.apply_snapshot("b", [], now), [left("bob")]);
    }
}
