//! Materialise the real framework `ApplicationInfo` / `PackageInfo` /
//! `ActivityInfo` / `ResolveInfo` objects through the Java bridge so the
//! framework's own `IPackageManager$Stub$Proxy` reads them.
//!
//! # Why materialise instead of hand-roll the wire format
//!
//! `ApplicationInfo.writeToParcel` writes ~70 fields, delegates to
//! `PackageItemInfo.writeToParcel`, writes a `SparseArray`, a `Parcelling`
//! boolean and a `TypedList`; `PackageInfo` adds six `Parcelable[]` arrays and
//! a `SigningInfo`. A hand-written byte codec is both huge and easy to get
//! subtly wrong (the existing prefix codec *did* assign `sourceDir` and
//! `minSdkVersion` to the wrong slots). The invariant in
//! `research/service-layer/REPORT.md` §3.6 is: *the only code that writes a
//! parcelable's bytes is that parcelable's own `writeToParcel`*. This module
//! follows it — it builds a real Java object, sets the typed fields, calls
//! `writeToParcel` into a real Java `Parcel`, then copies the marshalled bytes
//! into the transport reply.
//!
//! `raydo-services` cannot see the VM, so `PmsService` stashes the typed
//! description it served ([`raydo_services::pms::cached_description`]) and the
//! transport re-writes the reply here, synchronously, before it is handed back
//! to Java.

use raydo_parcel::Parcel;
use raydo_services::pms::{
    cached_description, cached_intent_activities, cached_provider_info, cached_provider_list,
    ActivityInfo as PmsActivityInfo, AppInfo, PackageInfo, ProviderInfo as PmsProviderInfo,
    ResolvedActivity,
};
use raydo_vm::heap::{ArrayData, Handle, Object};
use raydo_vm::javabridge::JavaValue;
use raydo_vm::Vm;

/// True when this module owns the reply for `method`.
#[must_use]
pub fn owns_method(method: &str) -> bool {
    matches!(
        method,
        "getApplicationInfo"
            | "getPackageInfo"
            | "getActivityInfo"
            | "resolveContentProvider"
            | "queryContentProviders"
            | "resolveIntent"
            | "queryIntentActivities"
    )
}

type JResult<T> = Result<T, String>;

/// The `pms_java` error prefix.
pub(crate) fn err(e: impl std::fmt::Display) -> String {
    format!("pms_java: {e}")
}

fn as_obj(v: JavaValue) -> JResult<Handle> {
    match v {
        JavaValue::Object(h) => Ok(h),
        JavaValue::Null => Err("pms_java: unexpected null object".into()),
        other => Err(format!("pms_java: expected object, got {}", other.kind())),
    }
}

fn set_str(vm: &mut Vm, obj: Handle, field: &str, value: &str) -> JResult<()> {
    let h = vm.new_string_rooted(value).map_err(err)?;
    vm.set_field(obj, field, JavaValue::Object(h)).map_err(err)
}

fn set_opt_str(vm: &mut Vm, obj: Handle, field: &str, value: &str) -> JResult<()> {
    if value.is_empty() {
        vm.set_field(obj, field, JavaValue::Null).map_err(err)
    } else {
        set_str(vm, obj, field, value)
    }
}

fn set_int(vm: &mut Vm, obj: Handle, field: &str, value: i32) -> JResult<()> {
    vm.set_field(obj, field, JavaValue::Int(value)).map_err(err)
}

fn set_bool(vm: &mut Vm, obj: Handle, field: &str, value: bool) -> JResult<()> {
    vm.set_field(obj, field, JavaValue::Boolean(value))
        .map_err(err)
}

/// Materialise a real `android.content.pm.ApplicationInfo`.
pub(crate) fn application_info(vm: &mut Vm, app: &AppInfo) -> JResult<Handle> {
    let h = vm
        .new_instance_ctor("android.content.pm.ApplicationInfo", "()V", &[])
        .map_err(err)?;
    set_str(vm, h, "packageName", &app.package_name)?;
    set_opt_str(vm, h, "name", &app.name)?;
    set_opt_str(vm, h, "className", &app.class_name)?;
    set_str(vm, h, "sourceDir", &app.source_dir)?;
    set_str(vm, h, "publicSourceDir", &app.public_source_dir)?;
    set_str(vm, h, "dataDir", &app.data_dir)?;
    set_str(
        vm,
        h,
        "deviceProtectedDataDir",
        &app.device_protected_data_dir,
    )?;
    set_str(
        vm,
        h,
        "credentialProtectedDataDir",
        &app.credential_protected_data_dir,
    )?;
    set_str(vm, h, "nativeLibraryDir", &app.native_library_dir)?;
    set_str(vm, h, "processName", &app.process_name)?;
    set_int(vm, h, "uid", app.uid)?;
    set_int(vm, h, "flags", app.flags)?;
    set_int(vm, h, "privateFlags", app.private_flags)?;
    set_int(vm, h, "targetSdkVersion", app.target_sdk)?;
    set_int(vm, h, "minSdkVersion", app.min_sdk)?;
    set_int(vm, h, "theme", app.theme)?;
    set_int(vm, h, "labelRes", app.label_res)?;
    set_int(vm, h, "icon", app.icon)?;
    let resource_dirs = string_array(vm, &app.resource_dirs)?;
    vm.set_field(h, "resourceDirs", JavaValue::Object(resource_dirs))
        .map_err(err)?;
    let split_names = string_array(vm, &app.split_names)?;
    vm.set_field(h, "splitNames", JavaValue::Object(split_names))
        .map_err(err)?;
    let shared_library_files = string_array(vm, &app.shared_library_files)?;
    vm.set_field(
        h,
        "sharedLibraryFiles",
        JavaValue::Object(shared_library_files),
    )
    .map_err(err)?;
    set_int(vm, h, "targetSandboxVersion", app.target_sandbox_version)?;
    Ok(h)
}

/// Materialise a real `android.content.pm.ActivityInfo`.
pub(crate) fn activity_info(vm: &mut Vm, app: &AppInfo, act: &PmsActivityInfo) -> JResult<Handle> {
    let h = vm
        .new_instance_ctor("android.content.pm.ActivityInfo", "()V", &[])
        .map_err(err)?;
    set_str(vm, h, "name", &act.name)?;
    set_str(vm, h, "packageName", &act.package_name)?;
    vm.set_field(h, "exported", JavaValue::Boolean(act.exported))
        .map_err(err)?;
    set_int(vm, h, "launchMode", act.launch_mode)?;
    set_int(vm, h, "flags", act.flags)?;
    set_int(vm, h, "theme", act.theme)?;
    set_opt_str(vm, h, "parentActivityName", &act.parent_activity_name)?;
    let app_h = application_info(vm, app)?;
    vm.set_field(h, "applicationInfo", JavaValue::Object(app_h))
        .map_err(err)?;
    Ok(h)
}

fn activity_array(vm: &mut Vm, app: &AppInfo, acts: &[PmsActivityInfo]) -> JResult<Handle> {
    let arr = vm
        .new_array_empty("android.content.pm.ActivityInfo", acts.len())
        .map_err(err)?;
    for (i, act) in acts.iter().enumerate() {
        let h = activity_info(vm, app, act)?;
        vm.set_array_element(arr, i, JavaValue::Object(h))
            .map_err(err)?;
    }
    Ok(arr)
}

fn string_array(vm: &mut Vm, values: &[String]) -> JResult<Handle> {
    let arr = vm
        .new_array_empty("java.lang.String", values.len())
        .map_err(err)?;
    for (i, s) in values.iter().enumerate() {
        let h = vm.new_string_rooted(s).map_err(err)?;
        vm.set_array_element(arr, i, JavaValue::Object(h))
            .map_err(err)?;
    }
    Ok(arr)
}

/// Materialise a real `android.content.pm.ProviderInfo`.
///
/// The field set is the API-34 `PackageItemInfo` -> `ComponentInfo` ->
/// `ProviderInfo` chain; the framework's own `writeToParcel` writes it in order.
pub(crate) fn provider_info(
    vm: &mut Vm,
    app: &AppInfo,
    provider: &PmsProviderInfo,
) -> JResult<Handle> {
    let h = vm
        .new_instance_ctor("android.content.pm.ProviderInfo", "()V", &[])
        .map_err(err)?;
    // PackageItemInfo
    set_str(vm, h, "name", &provider.name)?;
    set_str(vm, h, "packageName", &provider.package_name)?;
    set_int(vm, h, "labelRes", 0)?;
    vm.set_field(h, "nonLocalizedLabel", JavaValue::Null)
        .map_err(err)?;
    set_int(vm, h, "icon", 0)?;
    set_int(vm, h, "logo", 0)?;
    set_int(vm, h, "banner", 0)?;
    vm.set_field(h, "metaData", JavaValue::Null).map_err(err)?;
    // ComponentInfo
    let app_h = application_info(vm, app)?;
    vm.set_field(h, "applicationInfo", JavaValue::Object(app_h))
        .map_err(err)?;
    set_str(vm, h, "processName", &provider.process_name)?;
    vm.set_field(h, "splitName", JavaValue::Null).map_err(err)?;
    set_bool(vm, h, "enabled", true)?;
    set_bool(vm, h, "exported", provider.exported)?;
    set_bool(vm, h, "directBootAware", false)?;
    // ProviderInfo
    set_str(vm, h, "authority", &provider.authority)?;
    set_opt_str(vm, h, "readPermission", &provider.read_permission)?;
    set_opt_str(vm, h, "writePermission", &provider.write_permission)?;
    set_bool(vm, h, "grantUriPermissions", provider.grant_uri_permissions)?;
    set_bool(vm, h, "forceUriPermissions", false)?;
    vm.set_field(h, "uriPermissionPatterns", JavaValue::Null)
        .map_err(err)?;
    vm.set_field(h, "pathPermissions", JavaValue::Null)
        .map_err(err)?;
    set_bool(vm, h, "multiprocess", false)?;
    set_int(vm, h, "initOrder", provider.init_order)?;
    set_int(vm, h, "flags", 0)?;
    set_bool(vm, h, "isSyncable", true)?;
    Ok(h)
}

/// Materialise a `ParceledListSlice<ProviderInfo>` with the given providers.
///
/// Each entry carries its own package's `AppInfo`: a session installs more than
/// one package, so there is no single `applicationInfo` to nest.
fn provider_list_slice(
    vm: &mut Vm,
    providers: &[(AppInfo, PmsProviderInfo)],
) -> JResult<Option<Handle>> {
    if providers.is_empty() {
        return Ok(None);
    }
    let list = vm
        .new_instance_ctor("java.util.ArrayList", "()V", &[])
        .map_err(err)?;
    for (app, provider) in providers {
        let h = provider_info(vm, app, provider)?;
        vm.call_method(
            list,
            "add",
            "(Ljava/lang/Object;)Z",
            &[JavaValue::Object(h)],
        )
        .map_err(err)?;
    }
    let slice = vm
        .new_instance_ctor(
            "android.content.pm.ParceledListSlice",
            "(Ljava/util/List;)V",
            &[JavaValue::Object(list)],
        )
        .map_err(err)?;
    Ok(Some(slice))
}

/// Materialise a real `android.content.pm.PackageInfo`.
fn package_info(vm: &mut Vm, app: &AppInfo, pkg: &PackageInfo) -> JResult<Handle> {
    let h = vm
        .new_instance_ctor("android.content.pm.PackageInfo", "()V", &[])
        .map_err(err)?;
    set_str(vm, h, "packageName", &pkg.package_name)?;
    set_int(vm, h, "versionCode", pkg.version_code)?;
    set_str(vm, h, "versionName", &pkg.version_name)?;
    let app_h = application_info(vm, app)?;
    vm.set_field(h, "applicationInfo", JavaValue::Object(app_h))
        .map_err(err)?;
    let acts = activity_array(vm, app, &pkg.activities)?;
    vm.set_field(h, "activities", JavaValue::Object(acts))
        .map_err(err)?;
    vm.set_field(
        h,
        "firstInstallTime",
        JavaValue::Long(pkg.first_install_time),
    )
    .map_err(err)?;
    vm.set_field(h, "lastUpdateTime", JavaValue::Long(pkg.last_update_time))
        .map_err(err)?;
    let perms = string_array(vm, &pkg.requested_permissions)?;
    vm.set_field(h, "requestedPermissions", JavaValue::Object(perms))
        .map_err(err)?;
    Ok(h)
}

/// Write `obj.writeToParcel(parcel, 0)` into a fresh Java `Parcel` and return
/// the marshalled payload bytes.
pub(crate) fn write_object_payload(vm: &mut Vm, obj: Handle) -> JResult<Vec<u8>> {
    let parcel = as_obj(
        vm.call_static("android.os.Parcel", "obtain", "()Landroid/os/Parcel;", &[])
            .map_err(err)?,
    )?;
    vm.call_method(
        obj,
        "writeToParcel",
        "(Landroid/os/Parcel;I)V",
        &[JavaValue::Object(parcel), JavaValue::Int(0)],
    )
    .map_err(err)?;
    let bytes_h = as_obj(
        vm.call_method(parcel, "marshall", "()[B", &[])
            .map_err(err)?,
    )?;
    let bytes = byte_array(vm, bytes_h)
        .ok_or_else(|| "pms_java: marshall did not return [B".to_string())?;
    let _ = vm.call_method(parcel, "recycle", "()V", &[]);
    Ok(bytes)
}

fn byte_array(vm: &Vm, h: Handle) -> Option<Vec<u8>> {
    match vm.heap.get(h) {
        Some(Object::Array(a)) => match &a.data {
            ArrayData::Byte(v) => Some(v.iter().map(|&b| b as u8).collect()),
            _ => None,
        },
        _ => None,
    }
}

fn append(reply: &mut Parcel, bytes: &[u8]) -> JResult<()> {
    let mut tmp = Parcel::new();
    tmp.unmarshall(bytes);
    let len = tmp.data_size();
    reply.append_from(&tmp, 0, len).map_err(err)
}

/// Write a materialised typed object (presence marker + payload) or null.
pub(crate) fn typed_object(vm: &mut Vm, obj: Option<Handle>, reply: &mut Parcel) -> JResult<()> {
    match obj {
        None => {
            reply.write_int32(0);
            Ok(())
        }
        Some(h) => {
            reply.write_int32(1);
            let bytes = write_object_payload(vm, h)?;
            append(reply, &bytes)
        }
    }
}

/// Rewrite the reply for an `IPackageManager` method that returns a real Java
/// parcelable. The caller has already dispatched the handler, so the typed
/// description is in the cache.
///
/// Returns `Ok(false)` when this module does not own the method (the generic
/// reply is left untouched).
pub fn rewrite_reply(vm: &mut Vm, method: &str, reply: &mut Parcel) -> JResult<bool> {
    if !owns_method(method) {
        return Ok(false);
    }
    let Some(desc) = cached_description() else {
        return Ok(false);
    };
    // Reset the generic (prefix) reply; the Java object writes its own bytes.
    reply.reset();
    raydo_services::exception::write_no_exception(reply);

    match method {
        "getApplicationInfo" => {
            let h = application_info(vm, &desc.app)?;
            typed_object(vm, Some(h), reply)?;
        }
        "getPackageInfo" => {
            let h = package_info(vm, &desc.app, &desc.package)?;
            typed_object(vm, Some(h), reply)?;
        }
        "getActivityInfo" => {
            // The handler resolved a `ComponentName` and cached the matching
            // activity and its owning package's application record.
            match raydo_services::pms::cached_activity_info() {
                Some((app, a)) => {
                    let h = activity_info(vm, &app, &a)?;
                    typed_object(vm, Some(h), reply)?;
                }
                None => typed_object(vm, None, reply)?,
            }
        }
        "resolveContentProvider" => {
            // The handler resolved the authority and cached the matching
            // provider (or `None`).
            match cached_provider_info() {
                Some((app, p)) => {
                    let h = provider_info(vm, &app, &p)?;
                    typed_object(vm, Some(h), reply)?;
                }
                None => typed_object(vm, None, reply)?,
            }
        }
        "queryContentProviders" => {
            let list = provider_list_slice(vm, &cached_provider_list())?;
            typed_object(vm, list, reply)?;
        }
        "resolveIntent" => {
            // The handler matched the intent against every installed package's
            // declared filters and cached the matches (empty = no match).
            let first = cached_intent_activities().into_iter().next();
            let info = match first {
                Some(m) => Some(resolve_info(vm, &m)?),
                None => None,
            };
            typed_object(vm, info, reply)?;
        }
        "queryIntentActivities" => {
            let list = intent_activity_slice(vm, &cached_intent_activities())?;
            typed_object(vm, list, reply)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// Materialise a `ResolveInfo` for one matched activity, with the declared
/// filters the match was made against (`ResolveInfo.writeToParcel` writes
/// `filter` unconditionally, so it must be a real `IntentFilter`).
fn resolve_info(vm: &mut Vm, matched: &ResolvedActivity) -> JResult<Handle> {
    let h = vm
        .new_instance_ctor("android.content.pm.ResolveInfo", "()V", &[])
        .map_err(err)?;
    let act_h = activity_info(vm, &matched.app, &matched.activity)?;
    vm.set_field(h, "activityInfo", JavaValue::Object(act_h))
        .map_err(err)?;
    let filter = intent_filter(vm, &matched.declared)?;
    vm.set_field(h, "filter", JavaValue::Object(filter))
        .map_err(err)?;
    set_int(vm, h, "priority", 0)?;
    set_int(vm, h, "preferredOrder", 0)?;
    set_int(vm, h, "match", 0x0010_0000)?; // IntentFilter.MATCH_CATEGORY_EMPTY
    set_int(vm, h, "specificIndex", -1)?;
    vm.set_field(h, "isDefault", JavaValue::Boolean(false))
        .map_err(err)?;
    Ok(h)
}

/// Materialise the `IntentFilter` of a declared component.
fn intent_filter(vm: &mut Vm, declared: &raydo_services::ams::DeclaredComponent) -> JResult<Handle> {
    let filter = vm
        .new_instance_ctor("android.content.IntentFilter", "()V", &[])
        .map_err(err)?;
    // `IntentFilter.mActions` is the action list the framework matches with.
    let actions = vm
        .new_instance_ctor("java.util.ArrayList", "()V", &[])
        .map_err(err)?;
    for action in declared.filters.iter().flat_map(|f| f.actions.iter()) {
        let a = vm.new_string_rooted(action).map_err(err)?;
        vm.call_method(
            actions,
            "add",
            "(Ljava/lang/Object;)Z",
            &[JavaValue::Object(a)],
        )
        .map_err(err)?;
    }
    vm.set_field(filter, "mActions", JavaValue::Object(actions))
        .map_err(err)?;
    // Categories are stored as a bitmask plus a list with the special
    // categories; the list is what the framework's `matchCategories` reads for
    // the ones it does not model as bits (MAIN/LAUNCHER is 0x02000000).
    let categories = vm
        .new_instance_ctor("java.util.ArrayList", "()V", &[])
        .map_err(err)?;
    for category in declared.filters.iter().flat_map(|f| f.categories.iter()) {
        let c = vm.new_string_rooted(category).map_err(err)?;
        vm.call_method(
            categories,
            "add",
            "(Ljava/lang/Object;)Z",
            &[JavaValue::Object(c)],
        )
        .map_err(err)?;
    }
    vm.set_field(filter, "mCategories", JavaValue::Object(categories))
        .map_err(err)?;
    set_int(vm, filter, "mPriority", 0)?;
    Ok(filter)
}

/// Materialise a `ParceledListSlice<ResolveInfo>` with every match.
fn intent_activity_slice(vm: &mut Vm, matches: &[ResolvedActivity]) -> JResult<Option<Handle>> {
    if matches.is_empty() {
        return Ok(None);
    }
    let list = vm
        .new_instance_ctor("java.util.ArrayList", "()V", &[])
        .map_err(err)?;
    for matched in matches {
        let resolve = resolve_info(vm, matched)?;
        vm.call_method(
            list,
            "add",
            "(Ljava/lang/Object;)Z",
            &[JavaValue::Object(resolve)],
        )
        .map_err(err)?;
    }
    let slice = vm
        .new_instance_ctor(
            "android.content.pm.ParceledListSlice",
            "(Ljava/util/List;)V",
            &[JavaValue::Object(list)],
        )
        .map_err(err)?;
    Ok(Some(slice))
}
