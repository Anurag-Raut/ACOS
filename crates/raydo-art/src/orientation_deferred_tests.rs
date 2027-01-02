use super::*;
use raydo_services::atms::OrientationTarget;
use std::collections::BTreeMap;
use std::time::Instant;

fn target(process_tag: u32, token: u64, rotation: u8, generation: u64) -> OrientationTarget {
    OrientationTarget {
        process_tag,
        token,
        requested_orientation: 0,
        rotation,
        generation,
    }
}

#[test]
fn deferred_secondary_orientation_is_delivered_after_spawn_without_second_request() {
    let mut deferred = BTreeMap::new();
    let mut evidence = Vec::new();
    let now = Instant::now();
    let saved = target(2, 0x2_0000, 1, 1);
    assert!(
        select_orientation_target(
            vec![saved],
            |_| true,
            |tag| tag == 0,
            &mut deferred,
            &mut evidence,
            now,
        )
        .is_none(),
        "a target for an unspawned secondary process must be deferred"
    );
    assert_eq!(deferred.get(&2).unwrap().target, saved);
    assert!(evidence.is_empty());

    // SpawnWake registers tag 2 and the next drain runs with no new queued
    // setRequestedOrientation target. The saved rotation must still deliver.
    let delivered = select_orientation_target(
        Vec::new(),
        |_| true,
        |tag| tag == 0 || tag == 2,
        &mut deferred,
        &mut evidence,
        now,
    )
    .expect("ready deferred target must be delivered after spawn");
    assert_eq!(delivered, saved);
    assert!(deferred.is_empty());
    assert!(evidence.is_empty());
}

#[test]
fn newer_generation_replaces_superseded_deferred_orientation_work() {
    let mut deferred = BTreeMap::new();
    let mut evidence = Vec::new();
    let now = Instant::now();
    let token = 0x2_0000;
    let first = target(2, token, 1, 1);
    assert!(
        select_orientation_target(
            vec![first],
            |_| true,
            |tag| tag == 0,
            &mut deferred,
            &mut evidence,
            now,
        )
        .is_none()
    );
    assert_eq!(deferred.len(), 1);

    let replacement = target(2, token, 0, 2);
    assert!(
        select_orientation_target(
            vec![replacement],
            |_| true,
            |tag| tag == 0,
            &mut deferred,
            &mut evidence,
            now,
        )
        .is_none()
    );
    assert_eq!(deferred.len(), 1, "older deferred work must be dropped");
    assert_eq!(deferred.get(&2).unwrap().target, replacement);
    assert!(evidence.is_empty(), "superseded work must not time out");

    let newer_top = target(3, 0x3_0000, 1, 3);
    assert!(
        select_orientation_target(
            vec![newer_top],
            |_| true,
            |tag| tag == 0,
            &mut deferred,
            &mut evidence,
            now,
        )
        .is_none()
    );
    assert_eq!(deferred.len(), 1);
    assert_eq!(deferred.get(&3).unwrap().target, newer_top);
    assert!(
        select_orientation_target(
            Vec::new(),
            |_| true,
            |tag| tag == 0 || tag == 2,
            &mut deferred,
            &mut evidence,
            now,
        )
        .is_none(),
        "a spawned old tag must not deliver superseded work while the newer top is pending"
    );
    assert_eq!(
        select_orientation_target(
            Vec::new(),
            |_| true,
            |tag| tag == 0 || tag == 3,
            &mut deferred,
            &mut evidence,
            now,
        ),
        Some(newer_top)
    );
    assert!(deferred.is_empty());
    assert!(evidence.is_empty());
}
