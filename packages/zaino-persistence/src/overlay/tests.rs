use std::num::{NonZeroU32, NonZeroUsize};
use std::ops::Bound::Unbounded;

use zaino_primitives::types::{BlockHash, BlockRef, Height};

use super::Overlay;
use crate::backend::{
    sequence_key, BackendReader, MaintenanceReader, Namespace, NamespaceSpec, ScanDirection,
    ScanRange, Width, WriteOp,
};
use crate::error::{CommitError, ReadError};

const SEQ: Namespace = Namespace::new("seq");
const MAP: Namespace = Namespace::new("map");

fn specs() -> [NamespaceSpec; 2] {
    [
        NamespaceSpec::sequence(SEQ, Width::Variable),
        NamespaceSpec::map(MAP, NonZeroU32::MIN, NonZeroU32::MIN, true),
    ]
}

fn block(height: u32) -> BlockRef {
    BlockRef {
        hash: BlockHash::from([height as u8; 32]),
        height: Height::try_from(height).expect("test heights are small"),
    }
}

fn append(position: u64) -> WriteOp {
    WriteOp::Put {
        namespace: SEQ,
        key: sequence_key(position),
        value: vec![position as u8],
    }
}

fn put(key: u8) -> WriteOp {
    WriteOp::Put {
        namespace: MAP,
        key: vec![key],
        value: vec![key],
    }
}

fn delete(key: u8) -> WriteOp {
    WriteOp::Delete {
        namespace: MAP,
        key: vec![key],
    }
}

fn over(root: Option<u32>) -> Overlay {
    Overlay::new(&specs(), root.map(block)).expect("distinct specs")
}

fn value(overlay: &Overlay, namespace: Namespace, key: &[u8]) -> Option<Vec<u8>> {
    overlay
        .get(namespace, key)
        .expect("a declared key of its width")
}

/// Every entry of both namespaces, plus the tips.
fn view(overlay: &Overlay) -> impl PartialEq + std::fmt::Debug {
    (
        BackendReader::tip(overlay).expect("tip"),
        overlay.durable_tip().expect("durable tip"),
        overlay.scan(SEQ).expect("seq"),
        overlay.scan(MAP).expect("map"),
    )
}

#[test]
fn a_sequence_above_a_block_starts_at_its_first_append() {
    let overlay = over(Some(10))
        .with(block(11), vec![append(100)])
        .and_then(|overlay| overlay.with(block(12), vec![append(101)]))
        .expect("consecutive appends from any start");
    assert!(matches!(
        overlay.with(block(13), vec![append(103)]),
        Err(CommitError::NotNextPosition { .. })
    ));
    assert_eq!(
        value(&overlay, SEQ, &sequence_key(99)),
        None,
        "below the root: absent"
    );
    assert_eq!(value(&overlay, SEQ, &sequence_key(101)), Some(vec![101]));
}

#[test]
fn over_genesis_a_sequence_starts_at_zero() {
    assert!(matches!(
        over(None).with(block(0), vec![append(5)]),
        Err(CommitError::NotNextPosition { .. })
    ));
}

#[test]
fn map_keys_above_a_block() {
    let overlay = over(Some(10))
        .with(block(11), vec![delete(1), put(2)])
        .expect("a delete of an unseen key is a key below the root");
    assert!(matches!(
        overlay.with(block(12), vec![put(1)]),
        Err(CommitError::KeyRemoved { .. })
    ));
    assert!(matches!(
        overlay.with(block(12), vec![put(2)]),
        Err(CommitError::KeyExists { .. })
    ));
    let overlay = overlay
        .with(block(12), vec![delete(2)])
        .expect("a held key deletes");
    assert_eq!(value(&overlay, MAP, &[2]), None);
}

#[test]
fn over_genesis_every_key_rule_holds() {
    assert!(matches!(
        over(None).with(block(0), vec![delete(1)]),
        Err(CommitError::KeyAbsent { .. })
    ));
}

#[test]
fn a_commit_must_sit_above_the_tip() {
    assert!(matches!(
        over(Some(10)).with(block(10), vec![put(1)]),
        Err(CommitError::TipNotAbove { .. })
    ));
}

#[test]
fn a_refused_commit_and_the_parent_are_unchanged() {
    let parent = over(None)
        .with(block(0), vec![append(0), put(1)])
        .expect("genesis");
    let before = view(&parent);
    let child = parent
        .with(block(1), vec![append(1), delete(1)])
        .expect("child");
    assert!(parent.with(block(1), vec![append(1), put(1)]).is_err());
    assert_eq!(view(&parent), before, "the parent keeps its version");
    assert_eq!(value(&child, MAP, &[1]), None);
    assert_eq!(value(&parent, MAP, &[1]), Some(vec![1]));
}

/// Each version holds its own block's rows, so the later blocks replayed
/// over a new root equal them committed there, and are checked alike.
#[test]
fn the_last_rows_replay_over_a_new_root() {
    let blocks = [
        vec![append(0), put(1), put(2)],
        vec![append(1), delete(1)],
        vec![append(2), put(3)],
        vec![append(3), delete(2), put(4)],
    ];
    let last = |overlay: &Overlay| overlay.last_rows().ops().expect("unpacks");
    assert!(last(&over(None)).is_empty(), "nothing at the root");
    let mut versions = vec![over(None)];
    for (height, ops) in (0..).zip(&blocks) {
        let parent = versions.last().expect("a parent");
        let next = parent.with(block(height), ops.clone()).expect("block");
        assert_eq!(last(&next), *ops);
        versions.push(next);
    }
    let (mut replayed, mut fresh) = (over(Some(1)), over(Some(1)));
    for (height, (version, ops)) in (2..).zip(versions.iter().skip(3).zip(&blocks[2..])) {
        replayed = replayed
            .replay(block(height), version.last_rows())
            .expect("replays");
        fresh = fresh.with(block(height), ops.clone()).expect("block");
    }
    assert!(
        replayed.replay(block(9), versions[4].last_rows()).is_err(),
        "a replay is checked as a commit: its append is not the next"
    );
    assert_eq!(view(&replayed), view(&fresh));
    assert_eq!(replayed.durable_tip().expect("durable tip"), Some(block(1)));
}

/// Dropping the blocks through a new root, or undoing the last, leaves what
/// a replay over that root, or up to that block, holds: the same entries, and
/// the same answer to whatever is committed next.
#[test]
fn rebasing_and_undoing_equal_a_replay() {
    let blocks = [
        vec![append(0), put(1), put(2)],
        vec![append(1), append(2), delete(1)],
        vec![put(3)],
        vec![append(3), delete(2), put(4)],
        vec![put(5), append(4)],
    ];
    let replay = |root: Option<u32>, rows: &[Overlay]| {
        let first = root.map_or(0, |root| root + 1);
        (first..)
            .zip(&rows[first as usize..])
            .fold(over(root), |overlay, (height, version)| {
                overlay
                    .replay(block(height), version.last_rows())
                    .expect("replays")
            })
    };
    let versions: Vec<Overlay> = (0..)
        .zip(&blocks)
        .scan(over(None), |at, (height, ops)| {
            *at = at.with(block(height), ops.clone()).expect("block");
            Some(at.clone())
        })
        .collect();
    let whole = versions.last().expect("blocks");
    let next = [
        vec![append(5), put(6)],
        vec![append(4)],
        vec![put(1)],
        vec![put(2)],
        vec![delete(3)],
    ];
    let same = |left: &Overlay, right: &Overlay, label: &str| {
        assert_eq!(view(left), view(right), "{label}");
        assert_eq!(left.tip().expect("tip"), right.tip().expect("tip"));
        for ops in &next {
            let (left, right) = (
                left.with(block(9), ops.clone()),
                right.with(block(9), ops.clone()),
            );
            assert_eq!(left.is_ok(), right.is_ok(), "{label}: {ops:?}");
        }
    };
    for root in 0..4u32 {
        let covered: Vec<_> = versions[..=root as usize]
            .iter()
            .map(Overlay::last_rows)
            .collect();
        let rebased = whole.rebased(block(root), &covered).expect("rebases");
        same(&rebased, &replay(Some(root), &versions), "rebased");
        // the last block deletes nothing, so it can be undone
        let undone = rebased
            .undone(block(3), versions[3].last_rows())
            .expect("reads")
            .expect("no delete");
        same(&undone, &replay(Some(root), &versions[..4]), "undone");
        let further = undone.undone(block(2), versions[2].last_rows());
        match root {
            3 => assert!(further.is_err(), "the root's rows are not here"),
            _ => assert!(
                further.expect("reads").is_none(),
                "the block before deletes: what it held is not known"
            ),
        }
    }
    assert!(
        whole
            .rebased(block(0), &[versions[0].last_rows(); 2])
            .is_err(),
        "rows it does not hold cannot be dropped"
    );
}

#[test]
fn a_scan_of_an_undeclared_namespace_fails_once() {
    let range = ScanRange {
        lower: Unbounded,
        upper: Unbounded,
        direction: ScanDirection::Forward,
        chunk_bytes: NonZeroUsize::MIN,
    };
    let mut chunks = over(None).scan_range(Namespace::new("other"), range, |_, _| Some(()));
    assert!(matches!(
        chunks.next(),
        Some(Err(ReadError::NamespaceNotFound(_)))
    ));
    assert!(chunks.next().is_none());
}
