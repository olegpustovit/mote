//! Models one published idle socket and one transfer attempt. Linux readiness
//! and event delivery are covered by loopback tests, outside this model.
#[cfg(not(std_model))]
use loom as schedule;
#[cfg(not(std_model))]
use loom::{
    sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering::Relaxed}},
    thread,
};

#[cfg(std_model)]
use std::{sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering::Relaxed}}, thread};
#[cfg(std_model)]
mod schedule { pub fn model(f: impl Fn()) { for _ in 0..128 { f() } } }

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Socket(usize);
const ORIGINAL: Socket = Socket(1);
const REUSED: Socket = Socket(2);

struct Reservation(Arc<AtomicUsize>);
impl Drop for Reservation {
    fn drop(&mut self) { assert_eq!(self.0.fetch_sub(1, Relaxed), 1); }
}
struct Lease { socket: Socket, reservation: Arc<Reservation> }
#[derive(Default)]
enum Idle {
    #[default]
    Absent,
    Published(Lease),
    Moved,
}
struct Lane { idle: Idle, descriptor: Socket }
struct Group { counts: [usize; 2], inbox: Option<Lease> }
struct Model { group: Mutex<Group>, lane: Mutex<Lane> }

impl Model {
    fn take(&self, del_succeeds: bool) {
        let mut group = self.group.lock().unwrap();
        let mut lane = self.lane.lock().unwrap();
        if let Idle::Published(lease) = &lane.idle {
            // Duplicating the descriptor pins this socket identity under the publication lock.
            let duplicate = lane.descriptor;
            assert_eq!(duplicate, lease.socket, "descriptor recycled while published");
            // A failed DEL must leave ownership and the count with the original thread.
            if !del_succeeds { return }
            let taken = Idle::Moved;
            let Idle::Published(lease) = std::mem::replace(&mut lane.idle, taken) else { unreachable!() };
            assert_eq!(lease.socket, duplicate);
            group.counts[0] -= 1;
            group.counts[1] += 1;
            assert!(group.inbox.replace(lease).is_none());
        }
    }

    fn withdraw(&self, close: bool, old: Lease) -> Option<Lease> {
        let published = {
            let mut lane = self.lane.lock().unwrap();
            let state = std::mem::take(&mut lane.idle);
            // Closing the old descriptor and reusing its number must not affect a duplicate.
            if close || !matches!(state, Idle::Published(_)) { lane.descriptor = REUSED; }
            state
        };
        match published {
            Idle::Published(lease) => {
                assert_eq!(lease.socket, old.socket);
                assert_eq!(lease.reservation.0.load(Relaxed), 1);
                // Release the lane before acquiring the group, as on the close path.
                if close { self.group.lock().unwrap().counts[0] -= 1; None }
                else { Some(old) }
            }
            Idle::Moved | Idle::Absent => None,
        }
    }
}

fn handover(close: bool, del_succeeds: bool) {
    schedule::model(move || {
        let open = Arc::new(AtomicUsize::new(1));
        let reservation = Arc::new(Reservation(open.clone()));
        let old = Lease { socket: ORIGINAL, reservation: reservation.clone() };
        let m = Arc::new(Model {
            group: Mutex::new(Group { counts: [1, 0], inbox: None }),
            lane: Mutex::new(Lane { idle: Idle::Published(Lease { socket: ORIGINAL, reservation }), descriptor: ORIGINAL }),
        });
        let owner = { let m = m.clone(); thread::spawn(move || m.withdraw(close, old)) };
        let peer = { let m = m.clone(); thread::spawn(move || m.take(del_succeeds)) };
        let source = owner.join().unwrap();
        peer.join().unwrap();
        let mut group = m.group.lock().unwrap();
        let dest = group.inbox.take();
        let live = [source.is_some(), dest.is_some()];
        assert_eq!(group.counts, live.map(usize::from));
        assert!(!(live[0] && live[1]), "two readers for the same socket");
        assert!(close || live[0] || live[1], "resumption lost the connection");
        assert!(!live[1] || del_succeeds);
        assert_eq!(open.load(Relaxed), group.counts.iter().sum::<usize>());
        for (i, lease) in [source, dest].into_iter().enumerate() {
            if let Some(lease) = lease {
                assert_eq!(lease.socket, ORIGINAL);
                if i == 1 { assert_eq!(m.lane.lock().unwrap().descriptor, REUSED); }
                group.counts[i] -= 1;
            }
        }
        assert_eq!(group.counts, [0, 0]);
        assert_eq!(open.load(Relaxed), 0);
    });
}

#[test]
fn taking_races_with_owner_resuming() {
    handover(false, true);
}

#[test]
fn taking_races_with_owner_closing_and_descriptor_reuse() {
    handover(true, true);
}

#[test]
fn failed_epoll_removal_keeps_ownership_local() {
    handover(false, false);
    handover(true, false);
}
