use raydo_services::ams::{ActivityEntry, Task};
use raydo_services::atms::{AtmsState, Transition};

const GUEST_TAG: u64 = 1 << 32;
const PKG: &str = "dev.acos.fixtures.finishstart";

fn token(tag: u32, wire: u64) -> u64 {
    GUEST_TAG | (u64::from(tag) << 34) | wire
}

fn add_activity(atms: &mut AtmsState, tok: u64, class: &str, task_id: i32) {
    atms.ensure_activity(tok, class);
    atms.transition(tok, Transition::Create).expect("create");
    atms.transition(tok, Transition::Start).expect("start");
    atms.transition(tok, Transition::Resume).expect("resume");
    atms.activities
        .iter_mut()
        .find(|a| a.token == tok)
        .expect("record")
        .task_id = task_id;
    atms.ams.activities.push(ActivityEntry {
        token: tok,
        package: PKG.into(),
        class: class.into(),
        task_id,
        finished: false,
        reused: false,
    });
}

#[test]
fn finish_activity_affinity_finishes_same_affinity_from_top_down_until_different() {
    let mut atms = AtmsState::new();
    atms.process_started(0, PKG, 10_000, 0);
    atms.attach_application_for(0, token(0, 0x10), 1, PKG);
    atms.finish_attach_application_for(0, 1).expect("attach");
    atms.ams.manifests.activity_affinities.insert(
        (PKG.into(), "SplashActivity".into()),
        PKG.into(),
    );
    atms.ams.manifests.activity_affinities.insert(
        (PKG.into(), "AffinityActivity".into()),
        "dev.acos.fixtures.finishstart.affinity".into(),
    );
    atms.ams.manifests.activity_affinities.insert(
        (PKG.into(), "AffinityChildActivity".into()),
        "dev.acos.fixtures.finishstart.affinity".into(),
    );
    let splash = token(0, 0xa1);
    let affinity = token(0, 0xb1);
    let child = token(0, 0xc1);
    add_activity(&mut atms, splash, "SplashActivity", 10);
    add_activity(&mut atms, affinity, "AffinityActivity", 10);
    add_activity(&mut atms, child, "AffinityChildActivity", 10);
    atms.ams.tasks.push(Task {
        id: 10,
        activities: vec![splash, affinity, child],
        ..Task::default()
    });

    assert!(atms.finish_activity_affinity(child).expect("affinity"));
    assert!(atms.is_activity_finished(child));
    assert!(atms.is_activity_finished(affinity));
    assert!(
        !atms.is_activity_finished(splash),
        "a different task affinity below the boundary stays live"
    );
    assert!(atms.finish_activity_affinity(child).expect("repeat finish"));
    assert!(!atms.finish_activity_affinity(token(0, 0xff)).expect("unknown token"));
}
