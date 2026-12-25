use super::*;
use crate::testing::{Temp, run};
use mote::hash::sha256;
use std::os::unix::fs::MetadataExt;

fn bytes(n: usize) -> Vec<u8> { (0..n as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect() }
/// Both ways of building a file: without a name, and with a temporary one.
async fn begin(dir: &Dir, unnamed: bool) -> Save {
    let dir = dir.clone();
    Save { work: Some(Box::new(WRITE.run(move || Work::new(dir, 0, unnamed)).await.unwrap().unwrap())), buf: Vec::new() }
}
/// Lets the threads finish. After that nothing may hold a file, which holds its directory.
fn idle() { drop(WRITE.occupy()); assert_eq!(std::sync::Arc::strong_count(&KEPT.with_borrow(|k| k.clone().unwrap())), 3, "a file was not let go") }
thread_local!(static KEPT: std::cell::RefCell<Option<std::sync::Arc<OwnedFd>>> = const { std::cell::RefCell::new(None) });

#[test]
fn a_file_appears_whole_or_not_at_all() {
    let temp = Temp::new();
    let path = temp.0.clone();
    let temp = run(async move || {
        let dir = Dir::open(&path).unwrap().keep_free(0);
        KEPT.with_borrow_mut(|k| *k = Some(dir.fd.clone()));
        let mut linked = 0;
        for unnamed in [true, false] {
            for n in [0, 1, PIECE - 1, PIECE, 3 * PIECE + 7] {
                let all = bytes(n);
                let mut s = begin(&dir, unnamed).await.hashed();
                for b in all.chunks(10_007) { s.write(b).await.unwrap(); }
                assert_eq!(temp.names().iter().filter(|n| !n.starts_with(TEMPORARY)).count(), 0);
                if unnamed { assert_eq!(temp.names().len(), 0, "nothing for a crash to leave") } else { linked += temp.names().len() }
                let saved = s.commit("a").await.unwrap();
                assert_eq!((saved.bytes, saved.sha256), (n as u64, Some(sha256(&all))));
                assert_eq!(temp.names(), ["a"]);
                assert_eq!(std::fs::read(temp.join("a")).unwrap(), all);
                // The name is taken.
                let mut s = begin(&dir, unnamed).await;
                s.write(b"other").await.unwrap();
                assert_eq!(s.commit("a").await.err().unwrap().kind(), io::ErrorKind::AlreadyExists);
                assert_eq!(std::fs::read(temp.join("a")).unwrap(), all);
                let mut s = begin(&dir, unnamed).await;
                s.write(b"new").await.unwrap();
                assert!(s.replace("a").await.unwrap().sha256.is_none());
                assert_eq!((temp.names(), std::fs::read(temp.join("a")).unwrap()), (vec!["a".to_owned()], b"new".to_vec()));
                dir.remove("a").await.unwrap();
                // Dropped at any point.
                drop(begin(&dir, unnamed).await);
                let mut s = begin(&dir, unnamed).await;
                s.write(&all).await.unwrap();
                drop(s);
                idle();
                assert_eq!(temp.names(), [""; 0]);
            }
        }
        assert_eq!(linked, 5);
        temp
    });
    drop(temp);
}

#[test]
fn a_write_given_up_half_way_leaves_nothing_and_ends_the_file() {
    let temp = Temp::new();
    let path = temp.0.clone();
    run(async move || {
        let dir = Dir::open(&path).unwrap().keep_free(0);
        KEPT.with_borrow_mut(|k| *k = Some(dir.fd.clone()));
        // Given up while its first piece waits for a thread, and when that piece is written.
        for (unnamed, written) in [(true, false), (true, true), (false, false), (false, true)] {
            let mut s = begin(&dir, unnamed).await;
            let all = bytes(3 * PIECE);
            let mut busy = Some(WRITE.occupy());
            {
                let mut write = std::pin::pin!(s.write(&all));
                std::future::poll_fn(|cx| { assert!(write.as_mut().poll(cx).is_pending()); std::task::Poll::Ready(()) }).await;
                if written { busy = None; drop(WRITE.occupy()); }
            }
            drop(busy);
            assert!(s.commit("half").await.is_err());
            idle();
            assert_eq!(temp.names(), [""; 0]);
        }
    });
}

#[test]
fn a_full_disk_and_unsafe_names_are_errors() {
    let temp = Temp::new();
    let path = temp.0.clone();
    run(async move || {
        let dir = Dir::open(&path).unwrap();
        assert_eq!(dir.create(Some(1 << 60)).await.err().unwrap().kind(), io::ErrorKind::StorageFull);
        assert_eq!(dir.clone().keep_free(1 << 60).create(None).await.err().unwrap().kind(), io::ErrorKind::StorageFull);
        for name in ["", ".", "..", ".x", "a/b", "/a", "a\0b", ".mote-tmp-1", &"x".repeat(256)] {
            let s = dir.clone().keep_free(0).create(None).await.unwrap();
            assert_eq!(s.commit(name).await.err().unwrap().kind(), io::ErrorKind::InvalidInput, "{name}");
            assert!(dir.remove(name).await.is_err());
        }
        assert_eq!(temp.names(), [""; 0]);
    });
}

#[test]
fn only_leftovers_are_swept() {
    let temp = Temp::new();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(100);
    let mut held = Vec::new();
    for name in [".mote-tmp-old", ".mote-tmp-used", ".mote-tmp-new", "old", ".other"] {
        let f = File::create(temp.join(name)).unwrap();
        if name != ".mote-tmp-new" { f.set_modified(old).unwrap(); }
        if name == ".mote-tmp-used" { f.lock().unwrap(); held.push(f); }
    }
    Dir::open(&*temp).unwrap();
    assert_eq!(temp.names(), [".mote-tmp-new", ".mote-tmp-used", ".other", "old"]);
    assert_eq!(std::fs::metadata(temp.join("old")).unwrap().size(), 0);
}
