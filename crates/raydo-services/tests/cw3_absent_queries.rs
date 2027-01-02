//! CW-3: the honest "nothing there" answers that let an app past
//! `IPackageManager.getPropertyAsUser`, `wallpaper` and `appwidget`, and the
//! negative twins that must stay `UNSUPPORTED_ANDROID_API`.
//!
//! Requests carry the literal API-34 transaction codes and argument layouts of
//! the image's `framework.jar` (`$Stub$Proxy`), and each code is checked against
//! the generated table, so a regenerated table that moves one fails here.

use raydo_parcel::{BinderId, Parcel};
use raydo_services::exception::NO_EXCEPTION;
use raydo_services::module::{ModuleConfig, ModuleRegistry, Profile};
use raydo_services::{ServiceError, ServiceHost};

const PACKAGE: &str = "android.content.pm.IPackageManager";
const WALLPAPER: &str = "android.app.IWallpaperManager";
const APPWIDGET: &str = "com.android.internal.appwidget.IAppWidgetService";
const APP: &str = "com.example.app";

/// The Host an ordinary Session gets: `core`, tombstones and off nodes.
fn session_host() -> ServiceHost {
    let mut host = ServiceHost::new();
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
        .expect("core attaches");
    registry.install_tombstones(&mut host);
    host
}

fn transact(
    host: &mut ServiceHost,
    service: &str,
    descriptor: &str,
    (code, method): (u32, &str),
    args: impl FnOnce(&mut Parcel),
) -> Result<Parcel, ServiceError> {
    assert_eq!(
        raydo_aidl::lookup(descriptor, code).map(|m| m.name.as_str()),
        Some(method),
        "{descriptor} code {code}"
    );
    let binder = host
        .check_service(service)
        .expect("lookup")
        .unwrap_or_else(|| panic!("{service} is not published"));
    assert_eq!(host.descriptor_of(binder), Some(descriptor));
    let mut data = Parcel::new();
    data.write_interface_token(descriptor).expect("token");
    args(&mut data);
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, code, &mut data, &mut reply, 0)?;
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception header"), NO_EXCEPTION);
    Ok(reply)
}

/// The reply holds exactly `expected` after the exception header.
fn assert_ints(mut reply: Parcel, expected: &[i32], what: &str) {
    for value in expected {
        assert_eq!(reply.read_int32().expect(what), *value, "{what}");
    }
    assert_eq!(reply.data_avail(), 0, "{what}: trailing bytes");
}

fn assert_unsupported(result: Result<Parcel, ServiceError>, name: &str) {
    match result {
        Err(ServiceError::UnsupportedAndroidApi { method, .. }) => assert_eq!(method, name),
        Err(other) => panic!("{name}: expected UnsupportedAndroidApi, got {other:?}"),
        Ok(_) => panic!("{name} must not succeed"),
    }
}

fn str16(data: &mut Parcel, text: &str) {
    data.write_string16(text).expect("string");
}

fn component(data: &mut Parcel) {
    data.write_int32(1);
    str16(data, APP);
    str16(data, "com.example.app.Widget");
}

#[test]
fn get_property_as_user_answers_not_declared() {
    let mut host = session_host();
    let reply = transact(
        &mut host,
        "package",
        PACKAGE,
        (202, "getPropertyAsUser"),
        |d| {
            str16(d, "android.internal.PROPERTY_NO_APP_DATA_STORAGE");
            str16(d, APP);
            d.write_int32(-1); // className == null
            d.write_int32(0);
        },
    )
    .expect("getPropertyAsUser");
    assert_ints(reply, &[0], "null Property");
}

#[test]
fn notify_package_use_is_accepted_and_another_missing_call_stays_unsupported() {
    let mut host = session_host();
    let result = transact(
        &mut host,
        "package",
        PACKAGE,
        (105, "notifyPackageUse"),
        |d| {
            str16(d, APP);
            d.write_int32(0);
        },
    );
    let reply = result.expect("notifyPackageUse is accepted");
    assert_eq!(reply.data_avail(), 0, "void reply has no body");

    let result = transact(
        &mut host,
        "package",
        PACKAGE,
        (104, "hasSystemUidErrors"),
        |_| {},
    );
    assert_unsupported(result, "hasSystemUidErrors");
}

#[test]
fn wallpaper_queries_answer_no_wallpaper() {
    let mut host = session_host();
    let mut ask = |method, args: &dyn Fn(&mut Parcel)| {
        transact(&mut host, "wallpaper", WALLPAPER, method, args).expect("wallpaper query")
    };
    let ints = |n: usize| move |d: &mut Parcel| (0..n).for_each(|_| d.write_int32(0));
    let caller = |d: &mut Parcel| str16(d, APP);
    let callback = |d: &mut Parcel| {
        d.write_strong_binder(BinderId((1u64 << 32) | 7));
        d.write_int32(0);
        d.write_int32(0);
    };

    assert_ints(ask((22, "getWallpaperColors"), &ints(3)), &[0], "colors");
    assert_ints(ask((6, "getWallpaperIdForUser"), &ints(2)), &[-1], "id");
    assert_ints(ask((7, "getWallpaperInfo"), &ints(1)), &[0], "info");
    assert_ints(
        ask((8, "getWallpaperInfoWithFlags"), &ints(2)),
        &[0],
        "info with flags",
    );
    assert_ints(ask((18, "isWallpaperSupported"), &caller), &[0], "supported");
    assert_ints(ask((19, "isSetWallpaperAllowed"), &caller), &[0], "allowed");
    assert_ints(
        ask((25, "registerWallpaperColorsCallback"), &callback),
        &[],
        "register",
    );
    assert_ints(
        ask((26, "unregisterWallpaperColorsCallback"), &callback),
        &[],
        "unregister",
    );
}

#[test]
fn wallpaper_setters_stay_unsupported_and_bad_requests_are_rejected() {
    let mut host = session_host();
    for method in [
        (1, "setWallpaper"),
        (2, "setWallpaperComponentChecked"),
        (3, "setWallpaperComponent"),
        (10, "clearWallpaper"),
        (12, "setDimensionHints"),
        (30, "setWallpaperDimAmount"),
    ] {
        let result = transact(&mut host, "wallpaper", WALLPAPER, method, |_| {});
        assert_unsupported(result, method.1);
    }
    let truncated = transact(
        &mut host,
        "wallpaper",
        WALLPAPER,
        (22, "getWallpaperColors"),
        |_| {},
    );
    assert!(matches!(truncated, Err(ServiceError::BadRequest { .. })));
}

#[test]
fn appwidget_queries_answer_no_placed_widget() {
    let mut host = session_host();
    let mut ask = |method, args: &dyn Fn(&mut Parcel)| {
        transact(&mut host, "appwidget", APPWIDGET, method, args).expect("appwidget query")
    };
    let caller_and_id = |d: &mut Parcel| {
        str16(d, APP);
        d.write_int32(1);
    };

    // `writeIntArray(new int[0])` is a zero length; null would be -1.
    assert_ints(ask((25, "getAppWidgetIds"), &component), &[0], "ids");
    assert_ints(ask((19, "getAppWidgetInfo"), &caller_and_id), &[0], "info");
    assert_ints(
        ask((28, "isRequestPinAppWidgetSupported"), &|_| {}),
        &[0],
        "pin supported",
    );
    let mut options = ask((13, "getAppWidgetOptions"), &caller_and_id);
    assert_eq!(options.read_int32().expect("marker"), 1, "non-null Bundle");
    let bundle = raydo_services::parcelable::read_bundle(&mut options)
        .expect("bundle parses")
        .expect("non-null bundle");
    assert!(bundle.is_empty());
    assert_eq!(options.data_avail(), 0);

    // Notifying zero widget ids (empty or null array) is AOSP's early-return no-op.
    assert_ints(
        ask((17, "notifyAppWidgetViewDataChanged"), &|d| {
            str16(d, APP);
            d.write_int32(0); // int[0]
            d.write_int32(0x7f08_0001);
        }),
        &[],
        "notify empty ids",
    );
    assert_ints(
        ask((17, "notifyAppWidgetViewDataChanged"), &|d| {
            str16(d, APP);
            d.write_int32(-1); // null int[]
            d.write_int32(0x7f08_0001);
        }),
        &[],
        "notify null ids",
    );
    assert_ints(
        ask((18, "getInstalledProvidersForProfile"), &|d| {
            d.write_int32(1);
            d.write_int32(0);
            d.write_string16_opt(None).expect("null package");
        }),
        &[1, 0],
        "installed providers",
    );
}

#[test]
fn appwidget_host_and_mutation_calls_stay_unsupported() {
    let mut host = session_host();
    let caller_and_id = |d: &mut Parcel| {
        str16(d, APP);
        d.write_int32(1);
    };
    let mut refuse = |method: (u32, &'static str), args: &dyn Fn(&mut Parcel)| {
        let result = transact(&mut host, "appwidget", APPWIDGET, method, args);
        assert_unsupported(result, method.1);
    };

    refuse((3, "allocateAppWidgetId"), &caller_and_id);
    refuse((4, "deleteAppWidgetId"), &caller_and_id);
    // `AppWidgetManager.bindAppWidgetIdIfAllowed` sends `bindAppWidgetId`.
    refuse((22, "bindAppWidgetId"), &|d| {
        str16(d, APP);
        d.write_int32(1);
        d.write_int32(0);
        component(d);
        d.write_int32(0);
    });
    refuse((1, "startListening"), &|d| {
        d.write_strong_binder(BinderId((1u64 << 32) | 7));
        str16(d, APP);
        d.write_int32(1);
        d.write_int32(0);
    });
    refuse((27, "requestPinAppWidget"), &|d| {
        str16(d, APP);
        component(d);
        d.write_int32(0);
        d.write_int32(0);
    });
    refuse((15, "updateAppWidgetProvider"), &|d| {
        component(d);
        d.write_int32(0);
    });
    // Non-empty widget id notifications stay unsupported (no placed widgets exist).
    refuse((17, "notifyAppWidgetViewDataChanged"), &|d| {
        str16(d, APP);
        d.write_int32(1); // length 1
        d.write_int32(42); // appWidgetId
        d.write_int32(0x7f08_0001);
    });
}
