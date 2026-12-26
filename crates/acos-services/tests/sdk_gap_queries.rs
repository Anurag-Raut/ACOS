use acos_services::host::ServiceHost;
use acos_services::registry::install;
use acos_services::value::{Parcelable, Value};

fn call(host: &mut ServiceHost, service: &str, iface: &str, method: &str, args: &[Value]) -> Vec<Value> {
    let binder = host
        .check_service(service)
        .expect("check_service")
        .expect("service registered");
    host.invoke(binder, iface, method, args).expect("invoke")
}

#[test]
fn sdk_gap_queries_return_truthful_device_state() {
    let mut host = ServiceHost::new();
    let _handles = install(&mut host);

    assert_eq!(
        call(
            &mut host,
            "package",
            "android.content.pm.IPackageManager",
            "isAutoRevokeWhitelisted",
            &[Value::Str(Some("com.example.app".into()))],
        ),
        vec![Value::Bool(false)]
    );
    assert_eq!(
        call(
            &mut host,
            "package",
            "android.content.pm.IPackageManager",
            "canRequestPackageInstalls",
            &[Value::Str(Some("com.example.app".into())), Value::Int(0)],
        ),
        vec![Value::Bool(false)]
    );
    assert_eq!(
        call(
            &mut host,
            "audio",
            "android.media.IAudioService",
            "getRingerModeExternal",
            &[],
        ),
        vec![Value::Int(2)]
    );
    assert_eq!(
        call(
            &mut host,
            "audio",
            "android.media.IAudioService",
            "isMicrophoneMuted",
            &[],
        ),
        vec![Value::Bool(false)]
    );
    assert_eq!(
        call(
            &mut host,
            "activity",
            "android.app.IActivityManager",
            "getServices",
            &[Value::Int(50), Value::Int(0)],
        ),
        vec![Value::List(Some(Vec::new()))]
    );
    assert_eq!(
        call(
            &mut host,
            "activity",
            "android.app.IActivityManager",
            "getProcessesInErrorState",
            &[],
        ),
        vec![Value::List(Some(Vec::new()))]
    );
    assert_eq!(
        call(
            &mut host,
            "content",
            "android.content.IContentService",
            "getMasterSyncAutomatically",
            &[],
        ),
        vec![Value::Bool(false)]
    );
    assert_eq!(
        call(
            &mut host,
            "content",
            "android.content.IContentService",
            "getIsSyncable",
            &[
                Value::TypedObject(Parcelable::Null),
                Value::Str(Some("com.example.provider".into())),
            ],
        ),
        vec![Value::Int(0)]
    );
    assert_eq!(
        call(
            &mut host,
            "input_method",
            "com.android.internal.view.IInputMethodManager",
            "getEnabledInputMethodSubtypeList",
            &[Value::Str(None), Value::Bool(true), Value::Int(0)],
        ),
        vec![Value::List(Some(Vec::new()))]
    );
    assert_eq!(
        call(
            &mut host,
            "notification",
            "android.app.INotificationManager",
            "isNotificationPolicyAccessGranted",
            &[Value::Str(Some("com.example.app".into()))],
        ),
        vec![Value::Bool(false)]
    );
}
