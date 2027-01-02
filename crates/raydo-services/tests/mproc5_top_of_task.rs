//! MPROC5: the top-of-task rule across app processes.
//!
//! On a device `ActivityTaskSupervisor` sends the previous top's
//! `PauseActivityItem` and then its `StopActivityItem` to **that activity's own**
//! `IApplicationThread` when another process's activity resumes, and the item
//! that resumes the activity below a finished one goes to *its* process. Raydo
//! runs one process per package, so without this rule two guests both believe
//! they are resumed and the window stack has no owner.
//!
//! Rows:
//! * a cross-process resume queues exactly `PauseActivityItem` then
//!   `StopActivityItem` for the process that lost the top, encoded as the
//!   image's own `ClientTransaction` shape (item classes read back from the
//!   parcelable), and moves `tops` + the published foreground tag;
//! * finishing the new top queues one `ResumeActivityItem` for the activity
//!   below it when that one lives in the other process;
//! * a same-process resume queues nothing (the app's own framework watchers
//!   schedule those items; the host must not double-deliver).

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use raydo_services::ams::{AmsState, Task};
use raydo_services::atms::{AtmsState, Transition};
use raydo_services::value::{Parcelable, Value};

/// The peer's `JAVA_TAG`: a binder owned by a guest JVM.
const GUEST_TAG: u64 = 1 << 32;

/// A guest-minted token `wire` of process `tag` (the peer's binder-id layout).
fn token(tag: u32, wire: u64) -> u64 {
    GUEST_TAG | (u64::from(tag) << 34) | wire
}

fn state() -> AtmsState {
    let mut atms = AtmsState::new();
    atms.process_started(0, "dev.acos.fixtures.proca", 10_100, 0);
    atms.process_started(1, "dev.acos.fixtures.procb", 10_193, 0);
    atms.attach_application_for(0, token(0, 0x10), 1, "dev.acos.fixtures.proca");
    atms.attach_application_for(1, token(1, 0x10), 2, "dev.acos.fixtures.procb");
    atms
}

fn create_and_start(atms: &mut AtmsState, activity_token: u64, class: &str) {
    atms.ensure_activity(activity_token, class);
    atms.transition(activity_token, Transition::Create)
        .expect("create");
    atms.transition(activity_token, Transition::Start)
        .expect("start");
}

/// `(item class name, activity token)` of one queued lifecycle call, read back
/// from the encoded `ClientTransaction` parcelable.
fn encoded(call: &raydo_services::atms::PendingLifecycleCall) -> (String, u64) {
    assert_eq!(
        call.method, "scheduleTransaction",
        "delivered as IApplicationThread.scheduleTransaction"
    );
    let tag = &call.tag;
    let Value::TypedObject(Parcelable::Ordered { class, values }) = &call.args[0] else {
        panic!(
            "expected an encoded ClientTransaction, got {:?}",
            call.args[0]
        );
    };
    assert_eq!(class, "android.app.servertransaction.ClientTransaction");
    assert_eq!(
        *tag, 0,
        "the pause/stop belongs to the process that lost the top"
    );
    // `writeToParcel`: the activity-token presence flag + binder, the named
    // lifecycle request, then the callbacks-presence flag (false, and no list,
    // for a lifecycle-only transaction — MPROC6 / the image's bytecode).
    let Value::Cond {
        present: true,
        values: token_fields,
    } = &values[0]
    else {
        panic!(
            "expected the activity-token presence flag, got {:?}",
            values[0]
        );
    };
    let token = token_fields[0]
        .as_binder()
        .expect("mActivityToken binder")
        .0;
    let Value::NamedParcelable(Parcelable::Ordered { class, .. }) = &values[1] else {
        panic!("expected a named lifecycle request, got {:?}", values[1]);
    };
    assert_eq!(
        values[2],
        Value::Cond {
            present: false,
            values: Vec::new()
        },
        "a lifecycle-only transaction writes no callback list at all"
    );
    let item = class
        .rsplit('.')
        .next()
        .expect("class name has a segment")
        .to_string();
    (item, token)
}

#[test]
fn a_cross_process_resume_pauses_then_stops_the_previous_top() {
    let mut atms = state();
    let top = Arc::new(AtomicU32::new(0));
    atms.top_process = Some(Arc::clone(&top));
    let a = token(0, 0x101);
    let b = token(1, 0x201);
    create_and_start(&mut atms, a, "dev.acos.fixtures.proca/.ProcAActivity");
    atms.activity_resumed(a, true).expect("A resumes");
    assert_eq!(atms.tops.get(&0), Some(&a));
    assert_eq!(top.load(Ordering::Relaxed), 0);
    assert!(
        atms.pending_lifecycle_calls.is_empty(),
        "the first resume has no previous top to pause"
    );

    create_and_start(&mut atms, b, "dev.acos.fixtures.procb/.ProcBActivity");
    atms.activity_resumed(b, true).expect("B resumes");

    assert_eq!(
        atms.pending_lifecycle_calls.len(),
        2,
        "PauseActivityItem then StopActivityItem"
    );
    assert_eq!(
        encoded(&atms.pending_lifecycle_calls[0]),
        ("PauseActivityItem".to_string(), a)
    );
    assert_eq!(
        encoded(&atms.pending_lifecycle_calls[1]),
        ("StopActivityItem".to_string(), a)
    );
    assert_eq!(atms.tops.get(&1), Some(&b));
    assert_eq!(
        atms.tops.get(&0),
        None,
        "A is no longer the top of its process"
    );
    assert_eq!(
        top.load(Ordering::Relaxed),
        1,
        "the foreground tag follows the top (the launcher serves that process's tree)"
    );
}

#[test]
fn a_cross_process_launch_pauses_the_previous_top_once() {
    let mut atms = state();
    let a = token(0, 0x111);
    create_and_start(&mut atms, a, "dev.acos.fixtures.proca/.ProcAActivity");
    atms.activity_resumed(a, true).expect("A resumes");
    atms.pending_lifecycle_calls.clear();

    let b = token(1, 0x211);
    create_and_start(&mut atms, b, "dev.acos.fixtures.procb/.ProcBActivity");
    atms.pause_other_process_tops_for(b, true);
    assert_eq!(
        atms.pending_lifecycle_calls.len(),
        1,
        "the launch pauses the covered top before B resumes"
    );
    assert_eq!(
        encoded(&atms.pending_lifecycle_calls[0]),
        ("PauseActivityItem".to_string(), a)
    );
    atms.pending_lifecycle_calls.clear();

    atms.activity_resumed(b, true).expect("B resumes");
    assert_eq!(
        atms.pending_lifecycle_calls.len(),
        1,
        "B's resume adds the stop without a second pause"
    );
    assert_eq!(
        encoded(&atms.pending_lifecycle_calls[0]),
        ("StopActivityItem".to_string(), a)
    );
}

#[test]
fn finishing_the_new_top_resumes_the_activity_below_in_the_other_process() {
    let mut atms = state();
    let a = token(0, 0x102);
    let b = token(1, 0x202);
    create_and_start(&mut atms, a, "dev.acos.fixtures.proca/.ProcAActivity");
    atms.activity_resumed(a, true).expect("A resumes");
    create_and_start(&mut atms, b, "dev.acos.fixtures.procb/.ProcBActivity");
    atms.activity_resumed(b, true).expect("B resumes");
    // One task, A below B (what `startActivity` recorded: the task stack and
    // the activity entries it keeps beside it).
    atms.ams.tasks.push(Task {
        id: 10,
        activities: vec![a, b],
        ..Task::default()
    });
    for (token, class) in [
        (a, "dev.acos.fixtures.proca.ProcAActivity"),
        (b, "dev.acos.fixtures.procb.ProcBActivity"),
    ] {
        atms.ams.activities.push(raydo_services::ams::ActivityEntry {
            token,
            package: "fixture".into(),
            class: class.into(),
            task_id: 10,
            finished: false,
            reused: false,
        });
    }
    atms.pending_lifecycle_calls.clear();

    atms.finish_activity(b, 0, None).expect("B finishes");

    assert_eq!(atms.pending_lifecycle_calls.len(), 1);
    let call = &atms.pending_lifecycle_calls[0];
    assert_eq!((call.tag, call.method.as_str()), (0, "scheduleTransaction"));
    let Value::TypedObject(Parcelable::Ordered { values, .. }) = &call.args[0] else {
        panic!("expected an encoded ClientTransaction");
    };
    let Value::Cond {
        present: true,
        values: token_fields,
    } = &values[0]
    else {
        panic!("expected the activity-token presence flag");
    };
    let token_of = token_fields[0].as_binder().expect("mActivityToken").0;
    assert_eq!(token_of, a, "the resume is keyed on A's own token");
    let Value::NamedParcelable(Parcelable::Ordered { class, .. }) = &values[1] else {
        panic!("expected a named lifecycle request");
    };
    assert!(
        class.ends_with("ResumeActivityItem"),
        "expected ResumeActivityItem, got {class}"
    );
    assert_eq!(atms.tops.get(&0), Some(&a));
}

#[test]
fn a_same_process_resume_queues_nothing() {
    let mut atms = state();
    let first = token(0, 0x103);
    let second = token(0, 0x104);
    create_and_start(&mut atms, first, "dev.acos.fixtures.proca/.ProcAActivity");
    atms.activity_resumed(first, true).expect("first resumes");
    create_and_start(&mut atms, second, "dev.acos.fixtures.proca/.SecondActivity");
    atms.activity_resumed(second, true).expect("second resumes");
    assert!(
        atms.pending_lifecycle_calls.is_empty(),
        "the guest's own watchers schedule pause/stop inside one process"
    );
    assert_eq!(atms.tops.get(&0), Some(&second));
}

#[test]
fn a_late_resume_from_an_activity_below_a_live_one_in_its_task_is_stale() {
    let mut atms = state();
    let top = Arc::new(AtomicU32::new(0));
    atms.top_process = Some(Arc::clone(&top));
    let a = token(0, 0x301);
    let b = token(1, 0x302);
    create_and_start(&mut atms, a, "dev.acos.fixtures.proca/.ProcAActivity");
    create_and_start(&mut atms, b, "dev.acos.fixtures.procb/.ProcBActivity");
    atms.ams.tasks.push(Task {
        id: 10,
        activities: vec![a, b],
        ..Task::default()
    });
    for (token, class, package) in [
        (a, "ProcAActivity", "dev.acos.fixtures.proca"),
        (b, "ProcBActivity", "dev.acos.fixtures.procb"),
    ] {
        atms.ams
            .activities
            .push(raydo_services::ams::ActivityEntry {
                token,
                package: package.into(),
                class: class.into(),
                task_id: 10,
                finished: false,
                reused: false,
            });
    }
    atms.activity_resumed(b, true).expect("B resumes");
    atms.pending_lifecycle_calls.clear();

    atms.activity_resumed(a, true).expect("late A resume");

    assert!(
        atms.pending_lifecycle_calls.is_empty(),
        "the covered activity must not pause or stop the live activity above it"
    );
    assert_eq!(atms.tops.get(&1), Some(&b));
    assert_eq!(atms.tops.get(&0), None);
    assert_eq!(top.load(Ordering::Relaxed), 1);
}

#[test]
fn a_shade_overlay_takes_the_top_without_pausing_the_app() {
    let mut atms = state();
    let top = Arc::new(AtomicU32::new(0));
    atms.top_process = Some(Arc::clone(&top));
    let app = token(0, 0x110);
    create_and_start(&mut atms, app, "dev.acos.fixtures.proca/.ProcAActivity");
    atms.activity_resumed(app, true).expect("app resumes");
    atms.process_started(
        2,
        raydo_services::modules::notifications::SHADE_PACKAGE,
        0,
        0,
    );
    let shade = token(2, 0x210);
    create_and_start(
        &mut atms,
        shade,
        raydo_services::modules::notifications::SHADE_ACTIVITY,
    );
    atms.activity_resumed(shade, true).expect("shade resumes");

    assert!(
        atms.pending_lifecycle_calls.is_empty(),
        "the app stays resumed and gets no Pause or Stop"
    );
    assert!(
        atms.activities
            .iter()
            .find(|a| a.token == app)
            .expect("app record")
            .resumed
    );
    assert_eq!(atms.tops.get(&2), Some(&shade));
    assert_eq!(atms.tops.get(&0), None);
    assert_eq!(atms.previous_top, Some((0, app)));
    assert_eq!(top.load(Ordering::Relaxed), 2);

    atms.finish_activity(shade, 0, None).expect("shade finishes");
    assert!(
        atms.pending_lifecycle_calls.is_empty(),
        "the resumed app is not resumed a second time"
    );
    assert_eq!(atms.tops.get(&0), Some(&app));
    assert_eq!(top.load(Ordering::Relaxed), 0);
}

#[test]
fn a_normal_activity_on_top_pauses_stops_and_resumes_the_app() {
    let mut atms = state();
    let top = Arc::new(AtomicU32::new(0));
    atms.top_process = Some(Arc::clone(&top));
    let app = token(0, 0x111);
    create_and_start(&mut atms, app, "dev.acos.fixtures.proca/.ProcAActivity");
    atms.activity_resumed(app, true).expect("app resumes");
    let other = token(1, 0x211);
    create_and_start(&mut atms, other, "dev.acos.fixtures.procb/.ProcBActivity");
    atms.activity_resumed(other, true).expect("other resumes");

    assert_eq!(atms.pending_lifecycle_calls.len(), 2);
    assert_eq!(
        encoded(&atms.pending_lifecycle_calls[0]),
        ("PauseActivityItem".to_string(), app)
    );
    assert_eq!(
        encoded(&atms.pending_lifecycle_calls[1]),
        ("StopActivityItem".to_string(), app)
    );
    assert_eq!(top.load(Ordering::Relaxed), 1);

    atms.activity_paused(app).expect("app pauses");
    atms.activity_stopped(app, None).expect("app stops");
    atms.pending_lifecycle_calls.clear();
    atms.finish_activity(other, 0, None)
        .expect("other finishes");

    assert_eq!(atms.pending_lifecycle_calls.len(), 1);
    assert_eq!(
        encoded(&atms.pending_lifecycle_calls[0]),
        ("ResumeActivityItem".to_string(), app)
    );
    assert_eq!(atms.tops.get(&0), Some(&app));
    assert_eq!(top.load(Ordering::Relaxed), 0);
}

#[test]
fn the_status_is_data_not_a_guess() {
    let mut atms = AtmsState::new();
    atms.process_started(0, "pkg", 1, 0);
    atms.attach_application_for(0, token(0, 1), 1, "pkg");
    let a = token(0, 0x105);
    create_and_start(&mut atms, a, "pkg/.A");
    atms.activity_resumed(a, true).expect("resume");
    assert_eq!(atms.tops.get(&0), Some(&a));
    let _ = AmsState::new();
}

#[test]
fn an_adopted_token_resumes_through_create_start_and_resume() {
    // A token the guest minted (`new Binder()` in its launch) reaches ATMS for
    // the first time in `activityResumed`. The record starts in `Uncreated`,
    // so that report must establish the state; otherwise the very next honest
    // report a finishing activity sends is rejected (`Stop from Uncreated`,
    // measured in MPROC5b run1 for proc-b's finish).
    let mut atms = state();
    for process in &mut atms.processes {
        process.attached = true;
    }
    let a = token(0, 0x201);
    atms.activity_resumed(a, true).expect("resume");
    assert_eq!(
        atms.lifecycle_of(a),
        Some(raydo_services::atms::ActivityLifecycle::Resumed)
    );
    atms.activity_paused(a).expect("pause");
    atms.activity_stopped(a, None).expect("stop");
    atms.activity_destroyed(a).expect("destroy");
}

/// The bytes the guest's own `ClientTransaction(Parcel)` reader consumes.
///
/// The image's reader (`.cache/boot/android-34/dex/framework/classes.dex`,
/// API 34 UE1A) is: `readBoolean` (token present?) → `readStrongBinder` when
/// true → `readParcelable` (lifecycle request) → `readBoolean` (callbacks
/// present?) → `readParcelableList` when true. An absent member writes its
/// `false` marker and **no payload**, so the transaction's parcel must end
/// exactly after the callbacks marker. This row pins that byte shape: the
/// previous encoding wrote a binder behind a `false` token marker and a `-1`
/// list count behind a `false` callbacks marker, and the guest read a null
/// token (MPROC5b run0: `proc-a-paused-or-stopped-under-b` FAIL).
#[test]
fn the_lifecycle_transaction_parcels_exactly_like_the_image() {
    let item = raydo_services::atms::ClientTransactionItem::PauseActivity { finished: false, user_leaving: true, auto_entering_pip: false };
    let token = token(0, 0x101);
    let transaction = raydo_services::atms::ClientTransaction::lifecycle_parcelable(&item, token)
        .expect("PauseActivityItem has a decoded shape");
    let mut parcel = raydo_parcel::Parcel::new();
    raydo_services::parcelable::write_payload(&mut parcel, &transaction).expect("encode");

    // Decode with the image's reader semantics, field by field.
    let mut read = parcel.clone();
    read.set_data_position(0);
    assert!(read.read_bool().expect("token presence marker"));
    assert_eq!(
        read.read_strong_binder()
            .expect("mActivityToken")
            .map(|b| b.0),
        Some(token),
        "the reader consumes the token only because its marker is true"
    );
    let request_class = read
        .read_string16()
        .expect("mLifecycleStateRequest class name")
        .expect("the item is not null");
    assert_eq!(
        request_class,
        "android.app.servertransaction.PauseActivityItem"
    );
    let request = raydo_services::parcelable::read_payload(&request_class, &mut read)
        .expect("mLifecycleStateRequest payload");
    assert_eq!(
        request.class(),
        Some("android.app.servertransaction.PauseActivityItem")
    );
    assert!(
        !read.read_bool().expect("callbacks presence marker"),
        "the framework's own obtain leaves mActivityCallbacks null"
    );
    assert_eq!(
        read.remaining(),
        0,
        "nothing may follow the callbacks marker: an absent list writes no count"
    );
}
