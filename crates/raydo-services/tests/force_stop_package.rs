//! `IActivityManager.forceStopPackage`: permission check, stopped state,
//! broadcast exclusion and runtime cleanup.

use std::path::PathBuf;

use raydo_services::alarm_manager::AlarmRecord;
use raydo_services::ams::{
    ActivityEntry, BroadcastSender, IntentFacts, ServiceRecord, Task, TaskRoot,
    FLAG_INCLUDE_STOPPED_PACKAGES,
};
use raydo_services::atms::AtmsService;
use raydo_services::job_info::JobInfoFacts;
use raydo_services::job_scheduler::JobRecord;
use raydo_services::exception::EX_SECURITY;
use raydo_services::pms::FLAG_STOPPED;
use raydo_services::Value;
use raydo_services::{ServiceError, ServiceHost};

const AM: &str = "android.app.IActivityManager";
const PROC_A: &str = "dev.acos.fixtures.proca";
const PROC_B: &str = "dev.acos.fixtures.procb";

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/build/apps")
        .join(name)
}

fn two_package_host() -> ServiceHost {
    let mut host = ServiceHost::standard();
    host.set_host_side_services(true);
    host.install_package_from_apk_as(&fixture("proc-a.apk"), Some("/data/app/proc-a.apk"))
        .expect("install proc-a");
    let uid_b = host
        .install_extra_package_from_apk_as(
            &fixture("proc-b.apk"),
            Some("/data/app/proc-b.apk"),
            None,
        )
        .expect("install proc-b");
    host.ensure("android.app.IActivityTaskManager")
        .expect("task manager")
        .as_any_mut()
        .and_then(|any| any.downcast_mut::<AtmsService>())
        .expect("AtmsService")
        .seed_manifest_from_apk_with_uid(&fixture("proc-b.apk"), uid_b)
        .expect("seed proc-b manifest");
    host
}

fn am_call(
    host: &mut ServiceHost,
    method: &str,
    args: &[Value],
) -> Result<Vec<Value>, ServiceError> {
    let binder = host
        .check_service("activity")
        .expect("activity service lookup")
        .expect("activity service is registered");
    host.invoke(binder, AM, method, args)
}

fn force_stop(host: &mut ServiceHost, package: &str) -> Result<Vec<Value>, ServiceError> {
    am_call(
        host,
        "forceStopPackage",
        &[Value::Str(Some(package.to_string())), Value::Int(0)],
    )
}

struct IdentityGuard;

impl IdentityGuard {
    fn uid(uid: u32) -> Self {
        raydo_parcel::push_calling_identity(uid, 2000);
        Self
    }
}

impl Drop for IdentityGuard {
    fn drop(&mut self) {
        raydo_parcel::registry::pop_calling_identity();
    }
}

fn uid_for(host: &mut ServiceHost, package: &str) -> i32 {
    host.permission_store()
        .expect("permission store")
        .lock()
        .expect("lock")
        .uid_for_package(package)
        .map(|uid| uid as i32)
        .expect("package has a uid")
}

fn stopped(host: &mut ServiceHost, package: &str) -> bool {
    let service = host
        .ensure("android.app.IActivityManager")
        .expect("activity manager")
        .as_any_mut()
        .and_then(|any| any.downcast_mut::<AtmsService>())
        .expect("AtmsService");
    service
        .shared_state()
        .lock()
        .expect("lock")
        .ams
        .is_package_stopped(package)
}

#[test]
fn force_stop_requires_permission_and_shell_is_allowed() {
    let mut host = two_package_host();
    let uid_b = uid_for(&mut host, PROC_B);
    {
        let _identity = IdentityGuard::uid(uid_b as u32);
        let error = force_stop(&mut host, PROC_B).expect_err("an app uid is denied");
        match error {
            ServiceError::Android { code, message } => {
                assert_eq!(code, EX_SECURITY);
                assert!(message.contains("FORCE_STOP_PACKAGES"), "{message}");
            }
            other => panic!("expected SecurityException, got {other:?}"),
        }
    }
    assert!(!stopped(&mut host, PROC_B), "a denied stop changes nothing");
    {
        let _identity = IdentityGuard::uid(2000);
        assert_eq!(force_stop(&mut host, PROC_B).expect("shell may force-stop"), Vec::<Value>::new());
    }
    assert!(stopped(&mut host, PROC_B));
    let flags = host
        .ensure("android.content.pm.IPackageManager")
        .expect("package manager")
        .as_any_mut()
        .and_then(|any| any.downcast_mut::<raydo_services::pms::PmsService>())
        .expect("PmsService")
        .shared_state()
        .lock()
        .expect("lock")
        .lookup(Some(PROC_B))
        .expect("proc-b installed")
        .app
        .flags;
    assert_ne!(flags & FLAG_STOPPED, 0, "FLAG_STOPPED is published on ApplicationInfo");
    let kills = host
        .permission_store()
        .expect("permission store")
        .lock()
        .expect("lock")
        .take_pending_kills();
    assert!(kills.iter().any(|kill| kill.package == PROC_B), "force-stop queues the process kill");
}

#[test]
fn stopped_package_gets_no_broadcast_until_a_start_clears_it() {
    let mut host = two_package_host();
    {
        let _identity = IdentityGuard::uid(2000);
        force_stop(&mut host, PROC_B).expect("force-stop proc-b");
    }
    let state = host.atms().expect("atms state");
    let mut guard = state.lock().expect("lock");
    guard.ams.register_receiver(0x7100, PROC_B, vec!["dev.acos.fixtures.procb.PING".into()], Vec::new(), 0);
    let intent = IntentFacts::action("dev.acos.fixtures.procb.PING");
    let matched = guard
        .ams
        .broadcast(&intent, 0, 0, None, &BroadcastSender::system())
        .expect("broadcast");
    assert_eq!(matched, 0, "default broadcast excludes the stopped package");
    assert!(guard.ams.pending_receivers.is_empty());
    assert!(guard
        .ams
        .broadcast_skips
        .iter()
        .any(|skip| skip.receiver_package == PROC_B && skip.reason == "package stopped"));
    let mut included = intent.clone();
    included.flags = FLAG_INCLUDE_STOPPED_PACKAGES;
    let matched = guard
        .ams
        .broadcast(&included, 0, 0, None, &BroadcastSender::system())
        .expect("included broadcast");
    assert_eq!(matched, 1, "FLAG_INCLUDE_STOPPED_PACKAGES delivers");
    guard.ams.take_pending_receivers();
    let start = guard.ams.start_activity_from_shell(&IntentFacts::explicit(
        PROC_B,
        "dev.acos.fixtures.procb.ProcBActivity",
    ));
    assert!(
        matches!(start, Ok(Ok(_))),
        "start resolves: {start:?}"
    );
    assert!(!guard.ams.is_package_stopped(PROC_B), "next start clears FLAG_STOPPED");
    let matched = guard
        .ams
        .broadcast(&intent, 0, 0, None, &BroadcastSender::system())
        .expect("broadcast after start");
    assert_eq!(matched, 1, "broadcast reaches the package after its next start");
}

#[test]
fn force_stop_clears_tasks_services_alarms_jobs_and_notifications() {
    let mut host = two_package_host();
    let uid_b = uid_for(&mut host, PROC_B);
    let state = host.atms().expect("atms state");
    {
        let mut guard = state.lock().expect("lock");
        guard.ams.tasks.push(Task {
            id: 77,
            activities: vec![0x7700],
            root: Some(TaskRoot {
                package: PROC_B.into(),
                class: ".ProcBActivity".into(),
                affinity: None,
            }),
            ..Task::default()
        });
        guard.ams.tasks.push(Task {
            id: 78,
            activities: vec![0x7800],
            root: Some(TaskRoot {
                package: PROC_A.into(),
                class: ".ProcAActivity".into(),
                affinity: None,
            }),
            ..Task::default()
        });
        guard.ams.activities.push(ActivityEntry {
            token: 0x7700,
            package: PROC_B.into(),
            class: ".ProcBActivity".into(),
            task_id: 77,
            finished: false,
            reused: false,
        });
        guard.ams.activities.push(ActivityEntry {
            token: 0x7800,
            package: PROC_A.into(),
            class: ".ProcAActivity".into(),
            task_id: 78,
            finished: false,
            reused: false,
        });
        guard.ams.services.insert(
            format!("{PROC_B}/.EchoService"),
            ServiceRecord {
                package: PROC_B.into(),
                class: ".EchoService".into(),
                started: true,
                bind_count: 1,
            },
        );
        guard.ams.services.insert(
            format!("{PROC_A}/.EchoService"),
            ServiceRecord {
                package: PROC_A.into(),
                class: ".EchoService".into(),
                started: true,
                bind_count: 1,
            },
        );
        guard.ams.register_receiver(0x7200, PROC_B, vec!["x".into()], Vec::new(), 0);
    }
    host.alarm_state()
        .expect("alarm state")
        .lock()
        .expect("lock")
        .alarms
        .push(AlarmRecord {
            package: PROC_B.into(),
            uid: uid_b,
            kind: 0,
            trigger_at_ms: 1234,
            window_ms: 0,
            interval_ms: 0,
            flags: 0,
            sender: None,
            listener: None,
            listener_process_tag: None,
            listener_tag: None,
            alarm_clock: None,
            has_work_source: false,
            set_at_ms: 0,
            seq: 0,
        });
    host.job_state()
        .expect("job state")
        .lock()
        .expect("lock")
        .jobs
        .push(JobRecord {
            namespace: None,
            uid: uid_b,
            package: PROC_B.into(),
            facts: JobInfoFacts::default(),
            raw: Vec::new(),
            work_items: 0,
            scheduled_at_ms: 0,
            seq: 0,
            attempt: 0,
            reschedule_in_ms: None,
            eligible_at_ms: None,
        });
    let notification = host.notification_state().expect("notification state");
    notification
        .lock()
        .expect("lock")
        .posted
        .push((PROC_B.into(), 1));
    host.force_stop_package(PROC_B).expect("force-stop");
    let guard = state.lock().expect("lock");
    assert_eq!(guard.ams.tasks.len(), 1, "only the target task is removed");
    assert_eq!(guard.ams.tasks[0].id, 78);
    assert_eq!(guard.ams.activities.len(), 1, "only the target activity entry is removed");
    assert_eq!(guard.ams.activities[0].package, PROC_A);
    assert_eq!(guard.ams.services.len(), 1, "only the target service is removed");
    assert!(guard.ams.services.contains_key(&format!("{PROC_A}/.EchoService")));
    assert!(guard.ams.receivers.iter().all(|receiver| receiver.receiver != 0x7200));
    assert_eq!(
        host.job_state().expect("job state").lock().expect("lock").count_for_uid(uid_b),
        0
    );
    let alarms = host.alarm_state().expect("alarm state");
    assert!(alarms.lock().expect("lock").alarms.is_empty(), "alarms removed");
    assert!(notification.lock().expect("lock").posted.is_empty(), "notifications removed");
}

#[test]
fn kill_background_processes_checks_permission_and_queues_background_only() {
    let mut host = two_package_host();
    let uid_b = uid_for(&mut host, PROC_B);
    {
        let _identity = IdentityGuard::uid(uid_b as u32);
        let error = am_call(
            &mut host,
            "killBackgroundProcesses",
            &[Value::Str(Some(PROC_B.to_string())), Value::Int(0)],
        )
        .expect_err("an app uid without permission is denied");
        match error {
            ServiceError::Android { code, message } => {
                assert_eq!(code, EX_SECURITY);
                assert!(message.contains("KILL_BACKGROUND_PROCESSES"), "{message}");
            }
            other => panic!("expected SecurityException, got {other:?}"),
        }
    }
    assert!(
        host.permission_store()
            .expect("permission store")
            .lock()
            .expect("lock")
            .pending_kills()
            .is_empty(),
        "a denied call queues nothing"
    );
    {
        let permissions = host.permission_store().expect("permission store");
        let mut store = permissions.lock().expect("lock");
        store.uid_grants.push((
            uid_b,
            PROC_B.to_string(),
            vec!["android.permission.KILL_BACKGROUND_PROCESSES".to_string()],
        ));
    }
    {
        let _identity = IdentityGuard::uid(uid_b as u32);
        am_call(
            &mut host,
            "killBackgroundProcesses",
            &[Value::Str(Some(PROC_B.to_string())), Value::Int(0)],
        )
        .expect("a granted app uid may call killBackgroundProcesses");
    }
    {
        let _identity = IdentityGuard::uid(2000);
        am_call(
            &mut host,
            "killBackgroundProcesses",
            &[Value::Str(Some(PROC_B.to_string())), Value::Int(0)],
        )
        .expect("shell may call killBackgroundProcesses");
    }
    let kills = host
        .permission_store()
        .expect("permission store")
        .lock()
        .expect("lock")
        .take_pending_kills();
    assert_eq!(kills.len(), 2, "granted app and shell queue one kill each");
    assert!(kills.iter().all(|kill| kill.package == PROC_B && kill.background_only));
    assert!(
        host.permission_store()
            .expect("permission store")
            .lock()
            .expect("lock")
            .pending_kills()
            .is_empty(),
        "take_pending_kills drains the queue"
    );
}
