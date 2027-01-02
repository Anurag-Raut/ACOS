//! Parcelable codecs.
//!
//! The wire layout of a Java `Parcelable` is its own `writeToParcel` bytecode.
//! Raydo does not guess it: [`FieldOp`] tables are transcribed from the
//! mechanically-scanned `writeToParcel` of the Android 14 boot DEX (see
//! [`scan`] and `examples/scan_parcelables.rs`). The scanner is also a test
//! oracle: [`verify_prefix`] asserts that a table's op kinds are a prefix of the
//! real method, so drift is caught.
//!
//! ## Verification status
//!
//! `FULL` means every `Parcel.write*` in the real method is represented.
//! `PREFIX` means the leading fields (the ones Raydo reads/writes) match the real
//! order and the remainder is documented as a gap. `CURATED` means the type is
//! a small Raydo-owned value whose Java reader is not on the V1 path.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use raydo_parcel::{Parcel, ParcelError};
use raydo_protocol::ErrorCode;

use crate::error::{Result, ServiceError};
use crate::value::{Bundle, Parcelable, RawFdValue, Value};

/// One field in `writeToParcel` order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldOp {
    /// `writeInt`.
    Int,
    /// `writeLong`.
    Long,
    /// `writeFloat`.
    Float,
    /// `writeDouble`.
    Double,
    /// `writeBoolean`.
    Bool,
    /// `writeByte`.
    Byte,
    /// `writeChar`.
    Char,
    /// `writeString` (UTF-16).
    Str16,
    /// `TextUtils.writeToParcel`: an `int` kind marker followed by a
    /// `writeString8` (the non-spanned branch, `kind = 1`). Raydo only ever
    /// writes the unspanned/null form.
    CharSequence,
    /// `writeString8`.
    Str8,
    /// `writeStringArray` (`Parcel.writeString16Array`): an `int` count (`-1`
    /// for null) followed by each string as a **String16**.
    StringArray,
    /// `writeString8Array`: an `int` count (`-1` for null) followed by each
    /// string as a **String8**. Every `android.content.pm` parcelable uses this
    /// form for its `String[]` fields (`PackageInfo.splitNames`,
    /// `requestedPermissions`; `ApplicationInfo.split*`; `ComponentInfo.
    /// attributionTags`); the bytes differ from [`FieldOp::StringArray`] for
    /// every non-empty array, so the two are distinct ops, not aliases.
    String8Array,
    /// `writeStringList`: an `int` count (`-1` for null) followed by each
    /// string. Wire-identical to [`FieldOp::StringArray`]; separate so the
    /// decoded value is a [`Value::StringList`], which is what the Java reader
    /// builds (`Parcel.readStringList(ArrayList)`).
    StringList,
    /// `writeIntArray`.
    IntArray,
    /// `writeLongArray`.
    LongArray,
    /// `writeFloatArray`.
    FloatArray,
    /// `writeByteArray`.
    ByteArray,
    /// Bytes written verbatim (no length prefix, no padding added). This is for
    /// payloads the peer's own native code reads directly from the parcel, not
    /// through a Java `writeToParcel`: the image's
    /// `KeyCharacterMap.nativeReadFromParcel` / `readFromParcel` is the one
    /// user (W16). Reading such a payload back is unsupported, because its
    /// length is not on the wire.
    Raw,
    /// `writeSparseArray`. Raydo only models the `null` encoding (`-1`); a
    /// non-null `SparseArray` is a structured `UnsupportedParcelable`.
    SparseArray,
    /// An `int` size followed by that many **verbatim** bytes:
    /// `ParcelableParcel.writeToParcel` (`writeInt(mParcel.dataSize())` +
    /// `appendFrom`, `ParcelableParcel.java:66`). The bytes are a nested parcel
    /// Raydo carries without interpreting (`TextView.SavedState.editorState`);
    /// the size is on the wire, which is what [`FieldOp::Raw`] lacks.
    SizedBlob,
    /// `writeParcelable` (class name + payload).
    Named(&'static str),
    /// `writeTypedObject` (presence marker + payload).
    Typed(&'static str),
    /// `writeBundle`.
    Bundle,
    /// A raw file descriptor (`writeFileDescriptor`).
    Fd,
    /// A strong binder (`writeStrongBinder`) with no presence marker.
    Binder,
    /// `writeTypedArray` (an int count then each element's payload).
    TypedArray(&'static str),
    /// A nested `Parcelable` written as a bare payload (no class name and no
    /// presence marker). The API-34 `Configuration.writeToParcel` calls
    /// `windowConfiguration.writeToParcel(dest, flags)` directly, and
    /// `WindowConfiguration.writeToParcel` calls `mBounds.writeToParcel` and
    /// `mMaxBounds.writeToParcel` the same way; a `writeParcelable` /
    /// `writeTypedObject` op would add the wrong marker/class name.
    Nested(&'static str),
    /// A `writeParcelableList` argument: an int count then each element's
    /// class name + payload (`ClientTransaction.mCallbacks`).
    ParcelableList(&'static str),
    /// `android.os.WorkSource.mChains`: an `int` pre-allocation count (`-1` for
    /// null) followed, when non-negative, by a `writeParcelableList` (its own
    /// `int` count plus class name + payload per element). `WorkSource.writeToParcel`
    /// writes both ints on the wire (`WorkSource.java:1174-1178`), and
    /// `WorkSource(Parcel)` reads the pre-allocation count before
    /// `readParcelableList` reads the list count.
    OptParcelableList(&'static str),
    /// The *static* `ComponentName.writeToParcel(ComponentName, Parcel)`: a null
    /// component is one null `String16` (no presence word), a non-null one is
    /// the package then the class as two `String16`s. The value is a
    /// `ComponentName` parcelable, or [`Parcelable::Null`] for the null form.
    StaticComponentName,
    /// A field Raydo does not model; reads/writes a `null` of the given kind.
    IgnoredNamed(&'static str),
    /// A field Raydo does not model; reads/writes a `false` presence marker.
    IgnoredTyped(&'static str),
    /// A dynamic `writeValue`.
    Dynamic,
    /// A conditional group: a `writeInt` presence marker, then the nested
    /// fields when the marker is non-zero (API-34 `TaskDescription` writes its
    /// label, icon and icon filename this way). The nested list must be empty
    /// for an absent field.
    Cond(&'static [FieldOp]),
    /// `ResolveInfo`'s component union: an `int` marker `0` (none), `1`
    /// (`ActivityInfo`), `2` (`ServiceInfo`) or `3` (`ProviderInfo`) followed
    /// by that component's payload (`ResolveInfo.writeToParcel`, API 34). The
    /// value is a [`Value::Cond`] whose single body value is the component
    /// parcelable; its class picks the marker on write, and the marker picks
    /// the class on read.
    ComponentUnion,
    /// A conditional group with a one-byte presence marker: the API-34
    /// `NotificationChannel`/`NotificationChannelGroup` write every nullable
    /// field as `writeByte(0|1)` and only then the payload. Same body rule as
    /// [`FieldOp::Cond`].
    ByteCond(&'static [FieldOp]),
    /// A conditional group whose presence marker is `writeBoolean` — the same
    /// four-byte `0`/`1` int on the wire as [`FieldOp::Cond`], but a distinct
    /// dex call, so the image scan tells them apart. The image's
    /// `ClientTransaction.writeToParcel` guards its binder and its callback
    /// list this way (MPROC6); a `false` marker writes **no** payload at all,
    /// which MPROC5b measured on real ART (`proc-a-paused-or-stopped-under-b`
    /// failed while the encoder wrote a binder and a `-1` list behind `false`).
    BoolCond(&'static [FieldOp]),
    /// `Parcel.writePersistableBundle`: the same wire shape as [`FieldOp::Bundle`]
    /// (an int length, `-1` for null, then the `BaseBundle` map).
    PersistableBundle,
    /// `Parcel.writeTypedList`: an int count (`-1` for null) then each element's
    /// `writeTypedObject` presence marker + payload.
    TypedList(&'static str),
    /// `Parcel.writeStrongInterface`: a strong binder (`null` is allowed).
    Interface,
    /// A `writeInt` count followed by that many `writeTypedObject` elements
    /// (the API-34 `InsetsState.mSources` loop).
    CountedTyped(&'static str),
    /// A `writeInt` count followed by that many **bare** `writeToParcel`
    /// payloads (no presence marker, no class name). API-34
    /// `DisplayInfo.writeToParcel` writes `supportedModes` this way:
    /// `dest.writeInt(supportedModes.length)` then
    /// `supportedModes[i].writeToParcel(dest, flags)`, and `readFromParcel`
    /// mirrors it with `Display.Mode.CREATOR.createFromParcel(source)`.
    CountedNested(&'static str),
    /// A `writeInt` count followed by that many repetitions of a field
    /// sequence. This is the general form of the `writeInt(size); for (…)`
    /// loop AOSP writes inline or through a private helper:
    /// `NetworkCapabilities.writeParcelableArraySet` (`writeInt`, then a
    /// `writeParcelable` per element) and `LinkProperties.writeAddresses`
    /// (`writeInt`, then `writeByteArray` + `writeBoolean` + `writeInt` per
    /// `InetAddress`). The DEX oracle collapses a loop to one body pass, so a
    /// value consumes the body when the scanned calls continue with it and
    /// only the count when they do not (an empty or `null` list). Each
    /// element's values are carried as
    /// [`Value::Cond`]` { present: true, values }` in a [`Value::List`].
    Counted(&'static [FieldOp]),
    /// `writeList`: an `int` count (`-1` for `null`) followed by each element as
    /// a `writeValue` (API-34 `LinkProperties.mStackedLinks`). Raydo only writes
    /// the empty list, but a non-empty one round-trips through
    /// [`Value::Dynamic`].
    ValueList,
    /// One `LinkProperties.writeAddress` payload that has no list count
    /// (`mDhcpServerAddress`): a `writeByteArray`, then — for an
    /// `Inet6Address` — `writeBoolean(hasScopeId)` + `writeInt(scopeId)`.
    /// The IPv6 arm is dead for the dhcp field (the reader casts the address to
    /// `Inet4Address`), but the DEX oracle collapses the branch and sees the two
    /// calls, so they are matched while a `null`/IPv4 value writes only the byte
    /// array (which is exactly the framework's bytes for that value).
    Address,
    /// `DisplayCutout$ParcelableWrapper.writeCutoutToParcel`: an `int` variant
    /// marker (`-1` null, `0` `NO_CUTOUT`, `1` full cutout) and, for variant
    /// `1`, the full geometry. See [`read_cutout`]/[`write_cutout`].
    Cutout,
    /// `Parcel.writeArraySet`: an `int` count (`-1` for null) followed by that
    /// many `writeValue` payloads (`Parcel.java:1387-1393`). The one user is
    /// `Notification.writeToParcel`'s trailing `allPendingIntents`, whose
    /// elements are `PendingIntent`s (`VAL_PARCELABLE`).
    ArraySet,
    /// `android.graphics.drawable.Icon`: an `int` type tag and then the fields
    /// of that branch (`Icon.writeToParcel` switches on `mType`), followed by
    /// the nullable `ColorStateList` tint and the `BlendMode` value. See
    /// [`read_icon`]/[`write_icon`].
    Icon,
    /// A payload Raydo cannot model. Reading or writing it raises a structured
    /// `UnsupportedParcelable` rather than silently desynchronising the parcel.
    Unsupported(&'static str),
}

/// How faithfully a spec covers the real method.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verification {
    /// Every write call is represented.
    Full,
    /// The leading fields are represented in the real order.
    Prefix,
    /// An Raydo-owned value whose Java reader is not on the V1 path.
    Curated,
}

/// A parcelable wire spec.
#[derive(Debug)]
pub struct ParcelableSpec {
    /// Dotted class name.
    pub class: &'static str,
    /// Fields in `writeToParcel` order.
    pub fields: &'static [FieldOp],
    /// Coverage of the real method.
    pub verification: Verification,
}

/// The dotted class name of `android.view.DisplayInfo` (the codec key and the
/// name [`crate::display::DisplayInfo::to_parcelable`] writes).
pub const DISPLAY_INFO_CLASS: &str = "android.view.DisplayInfo";

/// Every codec Raydo ships.
pub static SPECS: &[ParcelableSpec] = &[
    ParcelableSpec {
        class: "android.graphics.Rect",
        fields: &[FieldOp::Int, FieldOp::Int, FieldOp::Int, FieldOp::Int],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.graphics.Point",
        fields: &[FieldOp::Int, FieldOp::Int],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.content.ComponentName",
        fields: &[FieldOp::Str16, FieldOp::Str16],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.content.pm.VersionedPackage",
        fields: &[FieldOp::Str8, FieldOp::Long],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.content.pm.SharedLibraryInfo",
        fields: &[
            FieldOp::Str8,                                              // path
            FieldOp::Str8,                                              // packageName
            FieldOp::Cond(&[FieldOp::String8Array]),                    // codePaths
            FieldOp::Str8,                                              // name
            FieldOp::Long,                                              // version
            FieldOp::Int,                                               // type
            FieldOp::Named("android.content.pm.VersionedPackage"),      // declaringPackage
            FieldOp::ValueList,                                         // dependentPackages
            FieldOp::TypedList("android.content.pm.SharedLibraryInfo"), // dependencies
            FieldOp::Bool,                                              // isNative
        ],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.content.pm.PackageItemInfo",
        fields: &[
            FieldOp::Str8,         // name
            FieldOp::Str8,         // packageName
            FieldOp::Int,          // banner
            FieldOp::CharSequence, // label (TextUtils.writeToParcel)
            FieldOp::Int,          // icon
            FieldOp::Int,          // labelRes
            FieldOp::Bundle,
            FieldOp::Int, // showUser
            FieldOp::Int, // showBadge (boolean on the wire)
        ],
        verification: Verification::Full,
    },
    // ApplicationInfo: the full API-34 `writeToParcel` (82 `Parcel.write*`
    // calls after `PackageItemInfo` is flattened). `maybeWriteSquashed` always
    // emits its `writeInt` marker when squashing is disabled, which is the case
    // for a directly-called `writeToParcel`. The `Parcelling` helpers
    // (`ForBoolean`, `ForStringSet`) are not `Parcel` methods and are invisible
    // to the scanner; Raydo keeps them as documented gaps in the byte stream.
    ParcelableSpec {
        class: "android.content.pm.ApplicationInfo",
        fields: &[
            FieldOp::Int,          // maybeWriteSquashed marker (0 = not squashed)
            FieldOp::Str8,         // PackageItemInfo.name
            FieldOp::Str8,         // PackageItemInfo.packageName
            FieldOp::Int,          // labelRes
            FieldOp::CharSequence, // label (TextUtils.writeToParcel)
            FieldOp::Int,          // icon
            FieldOp::Int,          // logo
            FieldOp::Bundle,       // metaData
            FieldOp::Int,          // banner
            FieldOp::Int,          // showUser
            FieldOp::Str8,                                              // taskAffinity
            FieldOp::Str8,                                              // permission
            FieldOp::Str8,                                              // processName
            FieldOp::Str8,                                              // className
            FieldOp::Int,                                               // theme
            FieldOp::Int,                                               // flags
            FieldOp::Int,                                               // privateFlags
            FieldOp::Int,                                               // privateFlagsExt
            FieldOp::Int,                                               // requiresSmallestWidthDp
            FieldOp::Int,                                               // compatibleWidthLimitDp
            FieldOp::Int,                                               // largestWidthLimitDp
            FieldOp::Cond(&[FieldOp::Long, FieldOp::Long]),             // storageUuid
            FieldOp::Str8,                                              // scanSourceDir
            FieldOp::Str8,                                              // scanPublicSourceDir
            FieldOp::Str8,                                              // sourceDir
            FieldOp::Str8,                                              // publicSourceDir
            FieldOp::String8Array,                                      // splitNames
            FieldOp::String8Array,                                      // splitSourceDirs
            FieldOp::String8Array,                                      // splitPublicSourceDirs
            FieldOp::SparseArray,                                       // splitDependencies
            FieldOp::Str8,                                              // nativeLibraryDir
            FieldOp::Str8,                                              // secondaryNativeLibraryDir
            FieldOp::Str8,                                              // nativeLibraryRootDir
            FieldOp::Int,          // nativeLibraryRootRequiresIsa
            FieldOp::Str8,         // primaryCpuAbi
            FieldOp::Str8,         // secondaryCpuAbi
            FieldOp::String8Array, // resourceDirs
            FieldOp::String8Array, // overlayPaths
            FieldOp::Str8,         // seInfo
            FieldOp::Str8,         // seInfoUser
            FieldOp::String8Array, // sharedLibraryFiles
            FieldOp::TypedList("android.content.pm.SharedLibraryInfo"), // sharedLibraryInfos
            FieldOp::Str8,         // dataDir
            FieldOp::Str8,         // deviceProtectedDataDir
            FieldOp::Str8,         // credentialProtectedDataDir
            FieldOp::Int,          // uid
            FieldOp::Int,          // minSdkVersion
            FieldOp::Int,          // targetSdkVersion
            FieldOp::Long,         // longVersionCode
            FieldOp::Int,          // enabled
            FieldOp::Int,          // enabledSetting
            FieldOp::Int,          // installLocation
            FieldOp::Str8,         // manageSpaceActivityName
            FieldOp::Str8,         // backupAgentName
            FieldOp::Int,          // descriptionRes
            FieldOp::Int,          // uiOptions
            FieldOp::Int,          // fullBackupContent
            FieldOp::Int,          // dataExtractionRulesRes
            FieldOp::Bool,         // crossProfile
            FieldOp::Int,          // networkSecurityConfigRes
            FieldOp::Int,          // category
            FieldOp::Int,          // targetSandboxVersion
            FieldOp::Str8,         // classLoaderName
            FieldOp::String8Array, // splitClassLoaderNames
            FieldOp::Int,          // compileSdkVersion
            FieldOp::Str8,         // compileSdkVersionCodename
            FieldOp::Str8,         // appComponentFactory
            FieldOp::Int,          // iconRes
            FieldOp::Int,          // roundIconRes
            FieldOp::Int,          // mHiddenApiPolicy
            FieldOp::Int,          // hiddenUntilInstalled
            FieldOp::Str8,         // zygotePreloadName
            FieldOp::Int,          // gwpAsanMode
            FieldOp::Int,          // memtagMode
            FieldOp::Int,          // nativeHeapZeroInitialized
            FieldOp::Int,          // requestRawExternalStorageAccess (ForBoolean)
            FieldOp::Long,         // createTimestamp
            FieldOp::Cond(&[FieldOp::Str16, FieldOp::Str16]), // mAppClassNamesByProcess
            FieldOp::Int,          // localeConfigRes
            FieldOp::Int,          // mKnownActivityEmbeddingCerts (ForStringSet)
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.content.pm.ComponentInfo",
        fields: &[
            FieldOp::Str8,         // PackageItemInfo.name
            FieldOp::Str8,         // PackageItemInfo.packageName
            FieldOp::Int,          // banner
            FieldOp::CharSequence, // label
            FieldOp::Int,          // icon
            FieldOp::Int,          // labelRes
            FieldOp::Bundle,
            FieldOp::Int, // showUser
            FieldOp::Int, // showBadge
            FieldOp::Nested("android.content.pm.ApplicationInfo"),
            FieldOp::Str8,         // processName
            FieldOp::Str8,         // splitName
            FieldOp::String8Array, // attributionTags
            FieldOp::Int,          // descriptionRes
            FieldOp::Int,          // enabled
            FieldOp::Int,          // exported
            FieldOp::Int,          // directBootAware
        ],
        verification: Verification::Full,
    },
    // `android.content.pm.ActivityInfo.writeToParcel` (API 34): the
    // `ComponentInfo` prefix, then the `ActivityInfo` fields including the
    // conditional `windowLayout`. The `sForStringSet.parcel` helper is invisible
    // to a `Parcel.write*` scanner (it is not a `Parcel` method).
    ParcelableSpec {
        class: "android.content.pm.ActivityInfo",
        fields: &[
            // ComponentInfo prefix
            FieldOp::Str8,
            FieldOp::Str8,
            FieldOp::Int,
            FieldOp::CharSequence,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Bundle,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Nested("android.content.pm.ApplicationInfo"),
            FieldOp::Str8,
            FieldOp::Str8,
            FieldOp::String8Array,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            // ActivityInfo
            FieldOp::Int,  // theme
            FieldOp::Int,  // launchMode
            FieldOp::Int,  // documentLaunchMode
            FieldOp::Str8, // permission
            FieldOp::Str8, // taskAffinity
            FieldOp::Str8, // targetActivity
            FieldOp::Str8, // launchToken
            FieldOp::Int,  // flags
            FieldOp::Int,  // privateFlags
            FieldOp::Int,  // screenOrientation
            FieldOp::Int,  // configChanges
            FieldOp::Int,  // softInputMode
            FieldOp::Int,  // uiOptions
            FieldOp::Str8, // parentActivityName
            FieldOp::Int,  // persistableMode
            FieldOp::Int,  // maxRecents
            FieldOp::Int,  // lockTaskLaunchMode
            FieldOp::Cond(&[FieldOp::Nested(
                "android.content.pm.ActivityInfo$WindowLayout",
            )]),
            FieldOp::Int,   // resizeMode
            FieldOp::Str8,  // requestedVrComponent
            FieldOp::Int,   // rotationAnimation
            FieldOp::Int,   // colorMode
            FieldOp::Float, // mMaxAspectRatio
            FieldOp::Float, // mMinAspectRatio
            FieldOp::Bool,  // supportsSizeChanges
            FieldOp::Int,   // mKnownActivityEmbeddingCerts (ForStringSet)
            FieldOp::Str8,  // requiredDisplayCategory
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.appwidget.AppWidgetProviderInfo",
        fields: &[
            FieldOp::Typed("android.content.ComponentName"),
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Typed("android.content.ComponentName"),
            FieldOp::Str16,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Typed("android.content.pm.ActivityInfo"),
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Bool,
        ],
        verification: Verification::Full,
    },
    // `PackageInfo.writeToParcel` (API 34): 43 `Parcel.write*` calls. The two
    // conditional members (`applicationInfo`, `signingInfo`) are `writeInt`
    // presence markers followed by a direct `writeToParcel`.
    //
    // `splitNames` and `requestedPermissions` are **`writeString8Array`**:
    // `PackageInfo.java:585,608` in the android-14 tag and
    // `Landroid/content/pm/PackageInfo;->writeToParcel` at `0x000b`/`0x0072` in
    // the image's `classes.dex`. Encoding them as String16 arrays (the old
    // `FieldOp::StringArray`) desynchronised every field after
    // `requestedPermissions`; the framework then read a `Signature[]` length
    // out of string payload bytes and threw
    // `OutOfMemoryError: Failed to allocate a 7676737936 byte allocation at
    // Parcel.createString8Array` for `getPackageInfo(pkg, 0x100024c0)`.
    // `android.content.pm.UserInfo.writeToParcel` (API 34,
    // `UserInfo.java:558`): 15 calls, including the API-34 `userType` string,
    // timestamps and profile fields. `IUserManager.getUsers` returns a
    // `List<UserInfo>`, and Bedstead's permission bootstrap needs it.
    ParcelableSpec {
        class: "android.content.pm.UserInfo",
        fields: &[
            FieldOp::Int,    // id
            FieldOp::Str8,   // name
            FieldOp::Str8,   // iconPath
            FieldOp::Int,    // flags
            FieldOp::Str8,   // userType
            FieldOp::Int,    // serialNumber
            FieldOp::Long,   // creationTime
            FieldOp::Long,   // lastLoggedInTime
            FieldOp::Str8,   // lastLoggedInFingerprint
            FieldOp::Bool,   // partial
            FieldOp::Bool,   // preCreated
            FieldOp::Int,    // profileGroupId
            FieldOp::Bool,   // guestToRemove
            FieldOp::Int,    // restrictedProfileParentId
            FieldOp::Int,    // profileBadge
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.content.pm.PackageInfo",
        fields: &[
            FieldOp::Str8,         // packageName
            FieldOp::String8Array, // splitNames
            FieldOp::Int,          // versionCode
            FieldOp::Int,          // versionCodeMajor
            FieldOp::Str8,         // versionName
            FieldOp::Int,          // baseRevisionCode
            FieldOp::IntArray,     // splitRevisionCodes
            FieldOp::Str8,         // sharedUserId
            FieldOp::Int,          // sharedUserLabel
            FieldOp::Cond(&[FieldOp::Nested("android.content.pm.ApplicationInfo")]),
            FieldOp::Long,     // firstInstallTime
            FieldOp::Long,     // lastUpdateTime
            FieldOp::IntArray, // gids
            FieldOp::TypedArray("android.content.pm.ActivityInfo"),
            FieldOp::TypedArray("android.content.pm.ActivityInfo"), // receivers
            FieldOp::TypedArray("android.content.pm.ServiceInfo"),
            FieldOp::TypedArray("android.content.pm.ProviderInfo"),
            FieldOp::TypedArray("android.content.pm.InstrumentationInfo"),
            FieldOp::TypedArray("android.content.pm.PermissionInfo"),
            FieldOp::String8Array, // requestedPermissions
            FieldOp::IntArray,     // requestedPermissionsFlags
            FieldOp::TypedArray("android.content.pm.Signature"),
            FieldOp::TypedArray("android.content.pm.ConfigurationInfo"),
            FieldOp::TypedArray("android.content.pm.FeatureInfo"),
            FieldOp::TypedArray("android.content.pm.FeatureGroupInfo"),
            FieldOp::TypedArray("android.content.pm.Attribution"),
            FieldOp::Int,  // installLocation
            FieldOp::Int,  // isStub
            FieldOp::Int,  // coreApp
            FieldOp::Int,  // requiredForAllUsers
            FieldOp::Str8, // restrictedAccountType
            FieldOp::Str8, // requiredAccountType
            FieldOp::Str8, // overlayTarget
            FieldOp::Str8, // overlayCategory
            FieldOp::Int,  // overlayPriority
            FieldOp::Bool, // mOverlayIsStatic
            FieldOp::Int,  // compileSdkVersion
            FieldOp::Str8, // compileSdkVersionCodename
            FieldOp::Cond(&[FieldOp::Nested("android.content.pm.SigningInfo")]),
            FieldOp::Bool, // isApex
            FieldOp::Bool, // isActiveApex
        ],
        verification: Verification::Full,
    },
    // `SigningDetails.writeToParcel` (API 34, `SigningDetails.java:815`): a
    // `writeBoolean(isUnknown)` (an unknown record stops there; Raydo never
    // sends one, it replies a null `signingInfo` instead), the signer
    // `Signature[]`, the signature-scheme version, `writeArraySet(mPublicKeys)`
    // (Raydo sends the null set, `-1`) and the past-certificate `Signature[]`
    // (the proof-of-rotation lineage, which `raydo-apk` does not parse: null).
    ParcelableSpec {
        class: "android.content.pm.ConfigurationInfo",
        fields: &[
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.content.pm.SigningDetails",
        fields: &[
            FieldOp::Bool,      // isUnknown
            FieldOp::TypedArray("android.content.pm.Signature"), // mSignatures
            FieldOp::Int,       // mSignatureSchemeVersion
            FieldOp::ArraySet,  // mPublicKeys
            FieldOp::TypedArray("android.content.pm.Signature"), // mPastSigningCertificates
        ],
        verification: Verification::Full,
    },
    // `SigningInfo.writeToParcel` (API 34): the one nested
    // `mSigningDetails.writeToParcel`, which `PackageInfo` writes with
    // `writeTypedObject` (the presence marker is `PackageInfo`'s `Cond`).
    ParcelableSpec {
        class: "android.content.pm.SigningInfo",
        fields: &[FieldOp::Nested("android.content.pm.SigningDetails")],
        verification: Verification::Full,
    },
    // `ProviderInfo.writeToParcel` (API 34): the `ComponentInfo` prefix then
    // the provider fields (28 `Parcel.write*` calls).
    // `android.content.pm.Signature.writeToParcel`: one `writeByteArray`
    // (the DER X.509 certificate). Read back by `PackageInfo.signatures`'s
    // `TypedArray` and by `Signature.CREATOR`.
    ParcelableSpec {
        class: "android.content.pm.Signature",
        fields: &[FieldOp::ByteArray],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.content.pm.ProviderInfo",
        fields: &[
            FieldOp::Str8,         // PackageItemInfo.name
            FieldOp::Str8,         // packageName
            FieldOp::Int,          // banner
            FieldOp::CharSequence, // label
            FieldOp::Int,          // icon
            FieldOp::Int,          // labelRes
            FieldOp::Bundle,       // metaData
            FieldOp::Int,          // showUser
            FieldOp::Int,          // showBadge
            FieldOp::Nested("android.content.pm.ApplicationInfo"),
            FieldOp::Str8,         // processName
            FieldOp::Str8,         // splitName
            FieldOp::String8Array, // attributionTags
            FieldOp::Int,          // descriptionRes
            FieldOp::Int,          // enabled
            FieldOp::Int,          // exported
            FieldOp::Int,          // directBootAware
            FieldOp::Str8,         // authority
            FieldOp::Str8,         // readPermission
            FieldOp::Str8,         // writePermission
            FieldOp::Int,          // grantUriPermissions
            FieldOp::Int,          // forceUriPermissions
            FieldOp::TypedArray("android.content.pm.PathPermission"),
            FieldOp::TypedArray("android.content.pm.PathPermission"),
            FieldOp::Int, // multiprocess
            FieldOp::Int, // initOrder
            FieldOp::Int, // flags
            FieldOp::Int, // isSyncable
        ],
        verification: Verification::Full,
    },
    // `ServiceInfo.writeToParcel` (API 34): the `ComponentInfo` prefix splice
    // then `permission`, `flags` and `mForegroundServiceType`. The DEX confirms
    // the `flags` write is second (the old prefix codec guessed `exported`).
    ParcelableSpec {
        class: "android.content.pm.ServiceInfo",
        fields: &[
            // ComponentInfo prefix (super.writeToParcel splice)
            FieldOp::Str8,         // PackageItemInfo.name
            FieldOp::Str8,         // packageName
            FieldOp::Int,          // banner
            FieldOp::CharSequence, // label
            FieldOp::Int,          // icon
            FieldOp::Int,          // labelRes
            FieldOp::Bundle,       // metaData
            FieldOp::Int,          // showUser
            FieldOp::Int,          // showBadge
            FieldOp::Nested("android.content.pm.ApplicationInfo"),
            FieldOp::Str8,         // processName
            FieldOp::Str8,         // splitName
            FieldOp::String8Array, // attributionTags
            FieldOp::Int,          // descriptionRes
            FieldOp::Int,          // enabled
            FieldOp::Int,          // exported (ComponentInfo)
            FieldOp::Int,          // directBootAware
            // ServiceInfo
            FieldOp::Str8, // permission
            FieldOp::Int,  // flags
            FieldOp::Int,  // mForegroundServiceType
        ],
        verification: Verification::Full,
    },
    // `InstrumentationInfo.writeToParcel` (API 34): the `PackageItemInfo`
    // prefix then 17 fields. `splitDependencies` is a `SparseArray` (Raydo
    // models only its `null` encoding; a non-null array is structured
    // `UnsupportedParcelable`).
    ParcelableSpec {
        class: "android.content.pm.InstrumentationInfo",
        fields: &[
            // PackageItemInfo prefix (super.writeToParcel splice)
            FieldOp::Str8,         // PackageItemInfo.name
            FieldOp::Str8,         // packageName
            FieldOp::Int,          // banner
            FieldOp::CharSequence, // label
            FieldOp::Int,          // icon
            FieldOp::Int,          // labelRes
            FieldOp::Bundle,       // metaData
            FieldOp::Int,          // showUser
            FieldOp::Int,          // showBadge
            // InstrumentationInfo
            FieldOp::Str8,         // targetPackage
            FieldOp::Str8,         // targetProcesses
            FieldOp::Str8,         // sourceDir
            FieldOp::Str8,         // publicSourceDir
            FieldOp::String8Array, // splitNames
            FieldOp::String8Array, // splitSourceDirs
            FieldOp::String8Array, // splitPublicSourceDirs
            FieldOp::SparseArray,  // splitDependencies
            FieldOp::Str8,         // dataDir
            FieldOp::Str8,         // deviceProtectedDataDir
            FieldOp::Str8,         // credentialProtectedDataDir
            FieldOp::Str8,         // primaryCpuAbi
            FieldOp::Str8,         // secondaryCpuAbi
            FieldOp::Str8,         // nativeLibraryDir
            FieldOp::Str8,         // secondaryNativeLibraryDir
            FieldOp::Int,          // handleProfiling
            FieldOp::Int,          // functionalTest
        ],
        verification: Verification::Full,
    },
    // `PermissionInfo.writeToParcel` (API 34): the `PackageItemInfo` prefix
    // then 8 fields. `knownCerts` is a `Parcelling.ForStringSet`; the scanner
    // only sees its leading `writeInt` (a null set writes `-1`), so the spec
    // models the null form and a non-null set is a documented gap.
    ParcelableSpec {
        class: "android.content.pm.PermissionInfo",
        fields: &[
            // PackageItemInfo prefix (super.writeToParcel splice)
            FieldOp::Str8,         // PackageItemInfo.name
            FieldOp::Str8,         // packageName
            FieldOp::Int,          // banner
            FieldOp::CharSequence, // label
            FieldOp::Int,          // icon
            FieldOp::Int,          // labelRes
            FieldOp::Bundle,       // metaData
            FieldOp::Int,          // showUser
            FieldOp::Int,          // showBadge
            // PermissionInfo
            FieldOp::Int,          // protectionLevel
            FieldOp::Int,          // flags
            FieldOp::Str8,         // group
            FieldOp::Str8,         // backgroundPermission
            FieldOp::Int,          // descriptionRes
            FieldOp::Int,          // requestRes
            FieldOp::CharSequence, // nonLocalizedDescription
            FieldOp::Int,          // knownCerts (ForStringSet leading int)
        ],
        verification: Verification::Full,
    },
    // `PermissionGroupInfo.writeToParcel` (SYSUI3B). The image's own
    // `classes.dex` was scanned for this order
    // (`classes.dex` -> `PermissionGroupInfo;->writeToParcel`, 8 calls after
    // `PackageItemInfo.writeToParcel`): five ints, the
    // `TextUtils.writeToParcel` description, then flags and priority. The
    // field names follow `base/core/java/android/content/pm/PermissionGroupInfo.java:192`,
    // which the image matches byte for byte (the Java differential harness
    // `crates/raydo-runtime/tests/parcelable_java.rs` re-emits these bytes with
    // the real framework and compares them).
    ParcelableSpec {
        class: "android.content.pm.PermissionGroupInfo",
        fields: &[
            // PackageItemInfo prefix (super.writeToParcel splice)
            FieldOp::Str8,         // PackageItemInfo.name
            FieldOp::Str8,         // packageName
            FieldOp::Int,          // banner
            FieldOp::CharSequence, // label
            FieldOp::Int,          // icon
            FieldOp::Int,          // labelRes
            FieldOp::Bundle,       // metaData
            FieldOp::Int,          // showUser
            FieldOp::Int,          // showBadge
            // PermissionGroupInfo
            FieldOp::Int,          // descriptionRes
            FieldOp::Int,          // requestRes
            FieldOp::Int,          // requestDetailResourceId
            FieldOp::Int,          // backgroundRequestResourceId
            FieldOp::Int,          // backgroundRequestDetailResourceId
            FieldOp::CharSequence, // nonLocalizedDescription
            FieldOp::Int,          // flags
            FieldOp::Int,          // priority
        ],
        verification: Verification::Full,
    },
    // `ResolveInfo.writeToParcel` (API 34): a component-type marker selects one
    // of `ActivityInfo`/`ServiceInfo`/`ProviderInfo` (1/2/3; [`FieldOp::
    // ComponentUnion`] writes the marker from the component's class), then an
    // optional `IntentFilter`, then the scalar match metadata. A present
    // `IntentFilter` is a structured `UnsupportedParcelable` (Raydo replies
    // with the filter absent).
    ParcelableSpec {
        class: "android.content.pm.ResolveInfo",
        fields: &[
            FieldOp::ComponentUnion,
            FieldOp::Cond(&[FieldOp::Nested("android.content.IntentFilter")]),
            FieldOp::Int,          // priority
            FieldOp::Int,          // preferredOrder
            FieldOp::Int,          // match
            FieldOp::Int,          // specificIndex
            FieldOp::Int,          // labelRes
            FieldOp::CharSequence, // nonLocalizedLabel
            FieldOp::Int,          // icon
            FieldOp::Str8,         // resolvePackageName
            FieldOp::Int,          // targetUserId
            FieldOp::Int,          // system
            FieldOp::Int,          // noResourceId
            FieldOp::Int,          // iconResourceId
            FieldOp::Int,          // handleAllWebDataURI
            FieldOp::Int,          // mAutoResolutionAllowed
            FieldOp::Int,          // isInstantAppAvailable
            FieldOp::Int,          // userHandle identifier
        ],
        verification: Verification::Full,
    },
    // `WallpaperInfo.writeToParcel` (API 34, `WallpaperInfo.java`): the
    // scalar metadata fields, then the `ResolveInfo` of the service.
    ParcelableSpec {
        class: "android.app.WallpaperInfo",
        fields: &[
            FieldOp::Str16,                                    // mSettingsActivityName
            FieldOp::Int,                                      // mThumbnailResource
            FieldOp::Int,                                      // mAuthorResource
            FieldOp::Int,                                      // mDescriptionResource
            FieldOp::Int,                                      // mContextUriResource
            FieldOp::Int,                                      // mContextDescriptionResource
            FieldOp::Int,                                      // mShowMetadataInPreview ? 1 : 0
            FieldOp::Int,                                      // mSupportsAmbientMode ? 1 : 0
            FieldOp::Str16,                                    // mSettingsSliceUri
            FieldOp::Int,                                      // mSupportMultipleDisplays ? 1 : 0
            FieldOp::Int,                                      // mShouldUseDefaultUnfoldTransition ? 1 : 0
            FieldOp::Nested("android.content.pm.ResolveInfo"), // mService
        ],
        verification: Verification::Full,
    },
    // `FeatureInfo.writeToParcel` (API 34, `FeatureInfo.java`):
    // `writeString8(name); writeInt(version); writeInt(reqGlEsVersion);
    // writeInt(flags)`.
    ParcelableSpec {
        class: "android.content.pm.FeatureInfo",
        fields: &[
            FieldOp::Str8, // name
            FieldOp::Int,  // version
            FieldOp::Int,  // reqGlEsVersion
            FieldOp::Int,  // flags
        ],
        verification: Verification::Full,
    },
    // `android.app.ContentProviderHolder.writeToParcel` (API 34): the
    // `ProviderInfo` payload with **no** presence marker (the framework calls
    // `info.writeToParcel(dest, 0)` directly), the provider as a strong binder,
    // the `ContentProviderConnection` token as a strong binder, then
    // `noReleaseNeeded` and `mLocal`. The earlier spec wrote a typed
    // `ProviderInfo` and a typed `IBinder`, which shifted every following field
    // by one int and hid the connection token.
    ParcelableSpec {
        class: "android.app.ContentProviderHolder",
        fields: &[
            FieldOp::Nested("android.content.pm.ProviderInfo"),
            FieldOp::Binder, // provider (IContentProvider)
            FieldOp::Binder, // connection (ContentProviderConnection)
            // `writeInt(noReleaseNeeded ? 1 : 0)` and `writeInt(mLocal ? 1 : 0)`
            // — `writeInt`, not `writeBoolean` (the DEX scan is authoritative).
            FieldOp::Int, // noReleaseNeeded
            FieldOp::Int, // mLocal
        ],
        verification: Verification::Full,
    },
    // DisplayInfo: the scalar leading order is transcribed from
    // `classes4.dex:Landroid/view/DisplayInfo;->writeToParcel`. The nested
    // `DisplayCutout`, `DisplayShape`, supported `Mode[]` and the trailing
    // `SparseArray` are modelled with Raydo-owned placeholders (gap list).
    // DisplayInfo: the **full** API-34 `writeToParcel`, transcribed line by line
    // from `android-14.0.0_r75`
    // `frameworks/base/core/java/android/view/DisplayInfo.java:587-647` and read
    // back in the mirror order of `readFromParcel`
    // (`DisplayInfo.java:520-584`). The two 2024-era `IgnoredNamed`
    // placeholders that desynchronised the framework's own reader are gone: the
    // cutout is written by [`FieldOp::Cutout`] and `supportedModes` by
    // [`FieldOp::CountedNested`].
    //
    // `Verification::Prefix` because the DEX scanner collapses the two `for`
    // loops (`supportedModes`, `supportedColorModes`) and the explicit
    // `writeInt(length)` of the first one; the field order is instead pinned by
    // `tests/displayinfo_api34.rs::displayinfo_spec_is_the_api34_write_order`
    // and proven byte-for-byte against a hand-built parcel.
    ParcelableSpec {
        class: DISPLAY_INFO_CLASS,
        fields: &[
            FieldOp::Int,                                                   // layerStack
            FieldOp::Int,                                                   // flags
            FieldOp::Int,                                                   // type
            FieldOp::Int,                                                   // displayId
            FieldOp::Int,                                                   // displayGroupId
            FieldOp::Named("android.view.DisplayAddress"),                  // address
            FieldOp::Named("android.hardware.display.DeviceProductInfo"),   // deviceProductInfo
            FieldOp::Str8,                                                  // name
            FieldOp::Int,                                                   // appWidth
            FieldOp::Int,                                                   // appHeight
            FieldOp::Int,    // smallestNominalAppWidth
            FieldOp::Int,    // smallestNominalAppHeight
            FieldOp::Int,    // largestNominalAppWidth
            FieldOp::Int,    // largestNominalAppHeight
            FieldOp::Int,    // logicalWidth
            FieldOp::Int,    // logicalHeight
            FieldOp::Cutout, // DisplayCutout.ParcelableWrapper.writeCutoutToParcel
            FieldOp::Int,    // rotation
            FieldOp::Int,    // modeId
            FieldOp::Float,  // renderFrameRate
            FieldOp::Int,    // defaultModeId
            FieldOp::Int,    // userPreferredModeId
            FieldOp::CountedNested("android.view.Display$Mode"), // supportedModes
            FieldOp::Int,    // colorMode
            FieldOp::IntArray, // supportedColorModes
            FieldOp::Named("android.view.Display$HdrCapabilities"), // hdrCapabilities
            FieldOp::Bool,   // minimalPostProcessingSupported
            FieldOp::Int,    // logicalDensityDpi
            FieldOp::Float,  // physicalXDpi
            FieldOp::Float,  // physicalYDpi
            FieldOp::Long,   // appVsyncOffsetNanos
            FieldOp::Long,   // presentationDeadlineNanos
            FieldOp::Int,    // state
            FieldOp::Int,    // committedState
            FieldOp::Int,    // ownerUid
            FieldOp::Str8,   // ownerPackageName
            FieldOp::Str8,   // uniqueId
            FieldOp::Int,    // removeMode
            FieldOp::Float,  // refreshRateOverride
            FieldOp::Float,  // brightnessMinimum
            FieldOp::Float,  // brightnessMaximum
            FieldOp::Float,  // brightnessDefault
            FieldOp::Typed("android.view.RoundedCorners"), // roundedCorners
            FieldOp::IntArray, // userDisabledHdrTypes
            FieldOp::Int,    // installOrientation
            FieldOp::Typed("android.view.DisplayShape"), // displayShape
            FieldOp::Typed("android.view.SurfaceControl$RefreshRateRange"), // layoutLimitedRefreshRate
            FieldOp::Float,                                                 // hdrSdrRatio
            FieldOp::SparseArray, // thermalRefreshRateThrottling
            FieldOp::Str8,        // thermalBrightnessThrottlingDataId
        ],
        verification: Verification::Prefix,
    },
    // `android.view.Display$Mode.writeToParcel`.
    //
    // The **image** build wins over the tag here: `android-14.0.0_r75`
    // `Display.java:2375-2382` writes `mVsyncRate` between `mPeakRefreshRate`
    // and `mAlternativeRefreshRates`, but the API-34 image's
    // `classes4.dex:Landroid/view/Display$Mode;->writeToParcel` has exactly six
    // `Parcel.write*` calls and no `writeFloat(mVsyncRate)` (verified with
    // `examples/scan-parcelables`). Raydo follows the image, because the image's
    // reader is the one that has to stay in sync.
    ParcelableSpec {
        class: "android.view.Display$Mode",
        fields: &[
            FieldOp::Int,        // mModeId
            FieldOp::Int,        // mWidth
            FieldOp::Int,        // mHeight
            FieldOp::Float,      // mPeakRefreshRate
            FieldOp::FloatArray, // mAlternativeRefreshRates
            FieldOp::IntArray,   // mSupportedHdrTypes
        ],
        verification: Verification::Full,
    },
    // `android.view.DisplayShape.writeToParcel` (DisplayShape.java:247-256).
    ParcelableSpec {
        class: "android.view.DisplayShape",
        fields: &[
            FieldOp::Str8,  // mDisplayShapeSpec
            FieldOp::Int,   // mDisplayWidth
            FieldOp::Int,   // mDisplayHeight
            FieldOp::Float, // mPhysicalPixelDisplaySizeRatio
            FieldOp::Int,   // mRotation
            FieldOp::Int,   // mOffsetX
            FieldOp::Int,   // mOffsetY
            FieldOp::Float, // mScale
        ],
        verification: Verification::Full,
    },
    // `android.view.SurfaceControl$RefreshRateRange.writeToParcel`
    // (SurfaceControl.java:2013-2016).
    ParcelableSpec {
        class: "android.view.SurfaceControl$RefreshRateRange",
        fields: &[FieldOp::Float, FieldOp::Float],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.view.Surface",
        fields: &[
            FieldOp::Str16,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Binder,
            FieldOp::Binder,
        ],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.hardware.display.VirtualDisplayConfig",
        fields: &[
            FieldOp::Str8,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Typed("android.view.Surface"),
            FieldOp::Str8,
            FieldOp::Int,
            FieldOp::Bool,
            FieldOp::ArraySet,
            FieldOp::Float,
        ],
        verification: Verification::Full,
    },
    // `android.graphics.Insets.writeToParcel` (Insets.java:181-186); the cutout's
    // `waterfallInsets`.
    ParcelableSpec {
        class: "android.graphics.Insets",
        fields: &[FieldOp::Int, FieldOp::Int, FieldOp::Int, FieldOp::Int],
        verification: Verification::Full,
    },
    // `android.app.ActivityManager$PendingIntentInfo.writeToParcel` (image dex
    // `framework/classes.dex`): `writeString(mCreatorPackage)`,
    // `writeInt(mCreatorUid)`, `writeBoolean(mImmutable)`,
    // `writeInt(mIntentSenderType)`. `IActivityManager.getInfoForIntentSender`
    // answers one, and the framework reads it on the `PendingIntent` path
    // (PIFILLIN).
    ParcelableSpec {
        class: "android.app.ActivityManager$PendingIntentInfo",
        fields: &[FieldOp::Str16, FieldOp::Int, FieldOp::Bool, FieldOp::Int],
        verification: Verification::Full,
    },
    // `android.os.LocaleList.writeToParcel` is a single `writeString8`
    // (`mStringRepresentation`); `Configuration` wraps it in
    // `writeTypedObject`.
    ParcelableSpec {
        class: "android.os.LocaleList",
        fields: &[FieldOp::Str8],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.os.RemoteCallback",
        fields: &[FieldOp::Binder],
        verification: Verification::Full,
    },
    // `android.app.WindowConfiguration.writeToParcel` (API 34):
    //   mBounds.writeToParcel(dest, flags)
    //   writeTypedObject(mAppBounds, flags)
    //   mMaxBounds.writeToParcel(dest, flags)
    //   writeInt(windowingMode/activityType/alwaysOnTop/rotation/
    //            displayWindowingMode/displayRotation)
    // The two `Rect` fields are direct `writeToParcel` calls, so they are
    // modelled as [`FieldOp::Nested`].
    ParcelableSpec {
        class: "android.app.WindowConfiguration",
        fields: &[
            FieldOp::Nested("android.graphics.Rect"), // mBounds
            FieldOp::Typed("android.graphics.Rect"),  // mAppBounds
            FieldOp::Nested("android.graphics.Rect"), // mMaxBounds
            FieldOp::Int,                             // windowingMode
            FieldOp::Int,                             // activityType
            FieldOp::Int,                             // alwaysOnTop
            FieldOp::Int,                             // rotation
            FieldOp::Int,                             // displayWindowingMode
            FieldOp::Int,                             // displayRotation
        ],
        verification: Verification::Full,
    },
    // `android.content.res.Configuration.writeToParcel` (API 34), transcribed
    // from `classes.dex:Landroid/content/res/Configuration;->writeToParcel`:
    //   writeFloat(fontScale)
    //   writeInt(mcc); writeInt(mnc)
    //   fixUpLocaleList(); writeTypedObject(mLocaleList)
    //   if (userSetLocale) writeInt(1) else writeInt(0)   [one op at runtime,
    //     two static `writeInt` branches; the scanner sees both]
    //   touchscreen, keyboard, keyboardHidden, hardKeyboardHidden,
    //   navigation, navigationHidden, orientation, screenLayout, colorMode,
    //   uiMode, screenWidthDp, screenHeightDp, smallestScreenWidthDp,
    //   densityDpi, compatScreenWidthDp, compatScreenHeightDp,
    //   compatSmallestScreenWidthDp
    //   windowConfiguration.writeToParcel(dest, flags)
    //   assetsSeq, seq, fontWeightAdjustment, mGrammaticalGender
    ParcelableSpec {
        class: "android.content.res.Configuration",
        fields: &[
            FieldOp::Float,                                     // fontScale
            FieldOp::Int,                                       // mcc
            FieldOp::Int,                                       // mnc
            FieldOp::Typed("android.os.LocaleList"),            // mLocaleList
            FieldOp::Int,                                       // userSetLocale
            FieldOp::Int,                                       // touchscreen
            FieldOp::Int,                                       // keyboard
            FieldOp::Int,                                       // keyboardHidden
            FieldOp::Int,                                       // hardKeyboardHidden
            FieldOp::Int,                                       // navigation
            FieldOp::Int,                                       // navigationHidden
            FieldOp::Int,                                       // orientation
            FieldOp::Int,                                       // screenLayout
            FieldOp::Int,                                       // colorMode
            FieldOp::Int,                                       // uiMode
            FieldOp::Int,                                       // screenWidthDp
            FieldOp::Int,                                       // screenHeightDp
            FieldOp::Int,                                       // smallestScreenWidthDp
            FieldOp::Int,                                       // densityDpi
            FieldOp::Int,                                       // compatScreenWidthDp
            FieldOp::Int,                                       // compatScreenHeightDp
            FieldOp::Int,                                       // compatSmallestScreenWidthDp
            FieldOp::Nested("android.app.WindowConfiguration"), // windowConfiguration
            FieldOp::Int,                                       // assetsSeq
            FieldOp::Int,                                       // seq
            FieldOp::Int,                                       // fontWeightAdjustment
            FieldOp::Int,                                       // mGrammaticalGender
        ],
        verification: Verification::Full,
    },
    // Transcribed from API-34
    // `classes.dex:Landroid/app/ActivityManager$TaskDescription;->writeToParcel`:
    //   int labelPresent; if (labelPresent) writeString(label)
    //   int iconPresent;  if (iconPresent)  Icon.writeToParcel
    //   int colorPrimary; int colorBackground; int statusBarColor; int navBarColor
    //   boolean ensureStatusBarContrast; boolean ensureNavBarContrast
    //   int resizeMode; int minWidth; int minHeight
    //   int iconFilenamePresent; if (iconFilenamePresent) writeString(iconFilename)
    //   int colorBackgroundFloating
    // The three presence branches are why this spec uses [`FieldOp::Cond`]; the
    // old linear six-field layout read the icon-presence marker as a string
    // length and rejected the parcel (W60-A blocker).
    ParcelableSpec {
        class: "android.app.ActivityManager$TaskDescription",
        fields: &[
            FieldOp::Cond(&[FieldOp::Str16]), // label
            FieldOp::Cond(&[FieldOp::Icon]),  // icon
            FieldOp::Int,                     // colorPrimary
            FieldOp::Int,                     // colorBackground
            FieldOp::Int,                     // statusBarColor
            FieldOp::Int,                     // navigationBarColor
            FieldOp::Bool,                    // ensureStatusBarContrastWhenTransparent
            FieldOp::Bool,                    // ensureNavigationBarContrastWhenTransparent
            FieldOp::Int,                     // resizeMode
            FieldOp::Int,                     // minWidth
            FieldOp::Int,                     // minHeight
            FieldOp::Cond(&[FieldOp::Str16]), // iconFilename
            FieldOp::Int,                     // colorBackgroundFloating
        ],
        verification: Verification::Curated,
    },
    // `android.window.SizeConfigurationBuckets.writeToParcel`:
    //   writeByte(bitmask: 1 horizontal, 2 vertical, 4 smallest,
    //   8 screenLayoutSize, 16 screenLayoutLongSet), then each int array
    //   whose flag bit is set.
    ParcelableSpec {
        class: "android.window.SizeConfigurationBuckets",
        fields: &[
            FieldOp::Byte,
            FieldOp::IntArray,
            FieldOp::IntArray,
            FieldOp::IntArray,
            FieldOp::IntArray,
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.view.autofill.AutofillId",
        fields: &[FieldOp::Int, FieldOp::Int],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.view.autofill.AutofillValue",
        fields: &[FieldOp::Int, FieldOp::Dynamic],
        verification: Verification::Curated,
    },
    // The real API-34 `InputDevice.writeToParcel` starts with the nested
    // `KeyCharacterMap`, then the scalar fields. `mMotionRanges` is written as
    // a trailing count + 7-field records; Raydo's synthetic devices carry zero
    // ranges, so only the (zero) count is modelled. `mHostUsiVersion` is a
    // nested two-int parcelable.
    ParcelableSpec {
        class: "android.view.InputDevice",
        fields: &[
            FieldOp::Nested("android.view.KeyCharacterMap"), // mKeyCharacterMap
            FieldOp::Int,                                    // mId
            FieldOp::Int,                                    // mGeneration
            FieldOp::Int,                                    // mControllerNumber
            FieldOp::Str16,                                  // mName
            FieldOp::Int,                                    // mVendorId
            FieldOp::Int,                                    // mProductId
            // NOTE: the image's `InputDevice(Parcel)` has **no mDeviceBus** here
            // (read from the image's classes4.dex; the r75 tag does), so a field
            // for it desynchronises every later field and stops the first
            // traversal. Do not add one.
            FieldOp::Str16, // mDescriptor
            FieldOp::Int,   // mIsExternal
            FieldOp::Int,   // mSources
            FieldOp::Int,   // mKeyboardType
            FieldOp::Str8,  // mKeyboardLanguageTag
            FieldOp::Str8,  // mKeyboardLayoutType
            FieldOp::Int,   // mHasVibrator
            FieldOp::Int,   // mHasMicrophone
            FieldOp::Int,   // mHasButtonUnderPad
            FieldOp::Int,   // mHasSensor
            FieldOp::Int,   // mHasBattery
            FieldOp::Nested("android.hardware.input.HostUsiVersion"),
            FieldOp::Int, // mAssociatedDisplayId
            FieldOp::Int, // numRanges
                          // The image's reader stops after the motion ranges: no view
                          // behaviour boolean on the wire.
        ],
        verification: Verification::Prefix,
    },
    // The image's native `KeyCharacterMap` payload (W16). The Java reader is
    // `KeyCharacterMap.nativeReadFromParcel` -> `KeyCharacterMap::readFromParcel`
    // in the image's libinput: `int32 deviceId`, `bool hasMap`, a raw
    // NUL-terminated+4-byte-padded `loadFileName` (`Parcel::writeCString`, no
    // length prefix), then the native map (type, overlay flag, keys with
    // behaviour lists, remap tables). It is not a Java `writeToParcel`, so the
    // bytes come from `keychars::KeyMap::parcel_bytes` (parsed from the stock
    // `/system/usr/keychars/*.kcm` the sysroot ships) and are written verbatim.
    ParcelableSpec {
        class: "android.view.KeyCharacterMap",
        fields: &[FieldOp::Raw],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.hardware.input.HostUsiVersion",
        fields: &[FieldOp::Int, FieldOp::Int],
        verification: Verification::Curated,
    },
    // `WifiDisplayStatus.writeToParcel` with no active display and no known
    // displays, followed by `WifiDisplaySessionInfo.writeToParcel`.
    ParcelableSpec {
        class: "android.hardware.display.WifiDisplayStatus",
        fields: &[
            FieldOp::Int,   // mFeatureState
            FieldOp::Int,   // mScanState
            FieldOp::Int,   // mActiveDisplayState
            FieldOp::Int,   // mActiveDisplay present
            FieldOp::Int,   // mDisplays.length
            FieldOp::Int,   // mClient
            FieldOp::Int,   // mSessionId
            FieldOp::Str16, // mGroupId
            FieldOp::Str16, // mPassphrase
            FieldOp::Str16, // mIP
        ],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.media.AudioRoutesInfo",
        fields: &[
            FieldOp::CharSequence, // bluetoothName
            FieldOp::Int,          // mainType
        ],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.hardware.OverlayProperties",
        fields: &[FieldOp::Bool, FieldOp::Bool],
        verification: Verification::Curated,
    },
    // Real API-34 `ParcelFileDescriptor.writeToParcel`:
    //   if (mCommFd != null) { writeInt(1); writeFileDescriptor(mFd); writeFileDescriptor(mCommFd); }
    //   else                { writeInt(0); writeFileDescriptor(mFd); }
    // The codec models the common no-`mCommFd` case (int marker + one fd); the
    // `$2.createFromParcel` reader reads exactly `readInt()` then
    // `readRawFileDescriptor()`. (A `mCommFd` descriptor pair is out of V1
    // scope; the scanner originally reported the prefix as a single `Fd`.)
    ParcelableSpec {
        class: "android.os.ParcelFileDescriptor",
        fields: &[FieldOp::Int, FieldOp::Fd],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.os.Bundle",
        fields: &[FieldOp::Bundle],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.content.PeriodicSync",
        fields: &[
            FieldOp::Named("android.accounts.Account"),
            FieldOp::Str16,
            FieldOp::Bundle,
            FieldOp::Long,
            FieldOp::Long,
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.content.SyncRequest",
        fields: &[
            FieldOp::Bundle,
            FieldOp::Long,
            FieldOp::Long,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Named("android.accounts.Account"),
            FieldOp::Str16,
        ],
        verification: Verification::Curated,
    },
    // `MemoryIntArray.writeToParcel` writes a single `ParcelFileDescriptor`;
    // the Settings provider hands the framework a generation counter in this
    // shape (REPORT §3.7). The Java reader is `MemoryIntArray.CREATOR`.
    ParcelableSpec {
        class: "android.util.MemoryIntArray",
        fields: &[FieldOp::Named("android.os.ParcelFileDescriptor")],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.os.IBinder",
        fields: &[FieldOp::Int],
        verification: Verification::Curated,
    },
    // `AbsSavedState.writeToParcel` (API 34, `AbsSavedState.java:79`; the
    // image's `classes3.dex` write sequence is one `writeParcelable`, checked
    // with `examples/scan_parcelables.rs`): exactly one super-state parcelable.
    // `View.onSaveInstanceState` answers the `EMPTY_STATE` singleton for a view
    // with nothing to save, whose class is the anonymous
    // `android.view.AbsSavedState$1`; that payload is the one **null**
    // parcelable, which is why both entries share this op list.
    //
    // The framework writes these into the saved-instance-state `Bundle` that
    // `IActivityClientController.activityStopped` carries, so without a codec a
    // *finishing* Activity's stop report was refused
    // (`no parcelable codec for android.view.AbsSavedState$1`, SYSUI1
    // pre-granted finding) and the caller never received its result.
    ParcelableSpec {
        class: "android.view.AbsSavedState",
        fields: &[FieldOp::Named("android.view.AbsSavedState")],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.view.AbsSavedState$1",
        fields: &[FieldOp::Named("android.view.AbsSavedState")],
        verification: Verification::Curated,
    },
    // The framework's own `View` saved states, transcribed from the image's
    // `classes4.dex` write sequences (`examples/scan_parcelables.rs`). Each
    // `writeToParcel` starts with `super.writeToParcel`, so every entry below
    // carries the **super's** fields first: `AbsSavedState` writes one
    // `writeParcelable`, and `View.BaseSavedState` then writes `mSavedData`,
    // `mStartActivityRequestWho`, `mIsAutofilled`, `mHideHighlight` and
    // `mAutofillViewId` (five words). A view hierarchy's
    // `onSaveInstanceState` puts one of these into the Bundle that
    // `IActivityClientController.activityStopped` carries, and the class name on
    // the wire is the concrete subclass, so each reachable subclass needs the
    // full layout (the engine does not splice a super's table in).
    ParcelableSpec {
        class: "android.view.View$BaseSavedState",
        fields: &[
            FieldOp::Named("android.view.AbsSavedState"),
            FieldOp::Int,   // mSavedData
            FieldOp::Str16, // mStartActivityRequestWho
            FieldOp::Bool,  // mIsAutofilled
            FieldOp::Bool,  // mHideHighlight
            FieldOp::Int,   // mAutofillViewId
        ],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        // `Toolbar.SavedState`: `expandedMenuItemId`, `isOverflowOpen`.
        class: "android.widget.Toolbar$SavedState",
        fields: &[
            FieldOp::Named("android.view.AbsSavedState"),
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::Bool,
            FieldOp::Bool,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
        ],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        // `ProgressBar.SavedState`: `progress`, `secondaryProgress`.
        class: "android.widget.ProgressBar$SavedState",
        fields: &[
            FieldOp::Named("android.view.AbsSavedState"),
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::Bool,
            FieldOp::Bool,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
        ],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        // `CompoundButton.SavedState`: the super's fields, then
        // `writeValue(mChecked)`.
        class: "android.widget.CompoundButton$SavedState",
        fields: &[
            FieldOp::Named("android.view.AbsSavedState"),
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::Bool,
            FieldOp::Bool,
            FieldOp::Int,
            FieldOp::Dynamic,
        ],
        verification: Verification::Curated,
    },
    // The remaining `View` saved states the framework's own widgets write. Same
    // shape: the `View.BaseSavedState` super fields, then the subclass's own.
    ParcelableSpec {
        // `ScrollView.SavedState` / `AdapterViewAnimator.SavedState`:
        // `scrollPosition` / `whichChild`.
        class: "android.widget.ScrollView$SavedState",
        fields: &[
            FieldOp::Named("android.view.AbsSavedState"),
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::Bool,
            FieldOp::Bool,
            FieldOp::Int,
            FieldOp::Int,
        ],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.widget.AdapterViewAnimator$SavedState",
        fields: &[
            FieldOp::Named("android.view.AbsSavedState"),
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::Bool,
            FieldOp::Bool,
            FieldOp::Int,
            FieldOp::Int,
        ],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        // `HorizontalScrollView.SavedState`: `scrollPosition`.
        class: "android.widget.HorizontalScrollView$SavedState",
        fields: &[
            FieldOp::Named("android.view.AbsSavedState"),
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::Bool,
            FieldOp::Bool,
            FieldOp::Int,
            FieldOp::Int,
        ],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        // `AbsSpinner.SavedState`: `selectedId` (long), `position`.
        class: "android.widget.AbsSpinner$SavedState",
        fields: &[
            FieldOp::Named("android.view.AbsSavedState"),
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::Bool,
            FieldOp::Bool,
            FieldOp::Int,
            FieldOp::Long,
            FieldOp::Int,
        ],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        // `CheckedTextView.SavedState` / `SearchView.SavedState`: super, then
        // `writeValue(checked)` / `writeValue(query)`.
        class: "android.widget.CheckedTextView$SavedState",
        fields: &[
            FieldOp::Named("android.view.AbsSavedState"),
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::Bool,
            FieldOp::Bool,
            FieldOp::Int,
            FieldOp::Dynamic,
        ],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.widget.SearchView$SavedState",
        fields: &[
            FieldOp::Named("android.view.AbsSavedState"),
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::Bool,
            FieldOp::Bool,
            FieldOp::Int,
            FieldOp::Dynamic,
        ],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        // `PhoneWindow.PanelFeatureState.SavedState` implements `Parcelable`
        // directly (no super state): `featureId`, `isOpen`, `isInExpandedMode`
        // and then — **only when `isOpen`** — `writeBundle(menuState)`
        // (`PhoneWindow.java:3706`, a branch on an already-written field, so
        // there is no presence word on the wire for it). A closed panel feature
        // (the state a stopped window carries) is exactly these three words;
        // the open form is a documented `PREFIX` gap the length check refuses
        // by name rather than mis-reading.
        class: "com.android.internal.policy.PhoneWindow$PanelFeatureState$SavedState",
        fields: &[FieldOp::Int, FieldOp::Int, FieldOp::Int],
        verification: Verification::Prefix,
    },
    ParcelableSpec {
        // `TextView.SavedState` (`TextView.java`, `SavedState.writeToParcel`):
        // the super's fields, then `selStart`, `selEnd`, `frozenWithFocus`, the
        // text and the two int-presence groups (`error`, `editorState`).
        class: "android.widget.TextView$SavedState",
        fields: &[
            FieldOp::Named("android.view.AbsSavedState"),
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::Bool,
            FieldOp::Bool,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::CharSequence,
            FieldOp::Cond(&[FieldOp::CharSequence]),
            FieldOp::Cond(&[FieldOp::SizedBlob]),
        ],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.view.textservice.SpellCheckerInfo",
        fields: &[FieldOp::Str16],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.view.textservice.SpellCheckerSubtype",
        fields: &[FieldOp::Int, FieldOp::Str16],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.app.ActivityManager$RunningAppProcessInfo",
        // `RunningAppProcessInfo.writeToParcel` (API 34): processName, pid, uid,
        // pkgList, pkgDeps, flags, lastTrimLevel, importance, lru,
        // importanceReasonCode, importanceReasonPid, the *static*
        // `ComponentName.writeToParcel` (a null component is a single null
        // String16, a non-null one two), importanceReasonImportance,
        // processState, isFocused (int), lastActivityTime.
        fields: &[
            FieldOp::Str16,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::StringArray,
            FieldOp::StringArray,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::StaticComponentName,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Long,
        ],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.app.ActivityManager$RunningServiceInfo",
        fields: &[
            FieldOp::StaticComponentName,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::Int,
            FieldOp::Long,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Long,
            FieldOp::Long,
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::Int,
        ],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.app.ActivityManager$ProcessErrorStateInfo",
        fields: &[
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::Str16,
            FieldOp::Str16,
            FieldOp::Str16,
        ],
        verification: Verification::Curated,
    },
    // `android.app.servertransaction.ClientTransaction.writeToParcel`, from the
    // **image's** bytecode (MPROC6, `dexdump -d` of
    // `.cache/boot/android-34/dex/framework/classes.dex`):
    //
    // ```text
    //   0x0000 iget-object v0, mActivityToken
    //   0x0009 writeBoolean(v0 != null)              // writeActivityToken
    //   0x000c if (v0 != null) writeStrongBinder(mActivityToken)
    //   0x0015 writeParcelable(mLifecycleStateRequest, flags)
    //   0x0018 iget-object v3, mActivityCallbacks
    //   0x001e writeBoolean(v3 != null)              // writeActivityCallbacks
    //   0x0021 if (v3 != null) writeParcelableList(mActivityCallbacks, flags)
    // ```
    //
    // Both booleans are **presence flags**: this build has no `mIsGlobal` and no
    // `mIsReady` field at all, and a null `mActivityCallbacks` (what the
    // framework's own `obtain` leaves, and what ATMS sends for a
    // lifecycle-only transaction) writes the `false` and then *nothing* — not a
    // null list and not an empty one.
    ParcelableSpec {
        class: "android.app.servertransaction.ClientTransaction",
        fields: &[
            FieldOp::BoolCond(&[FieldOp::Binder]), // mActivityToken != null
            FieldOp::Named("android.app.servertransaction.ActivityLifecycleItem"),
            FieldOp::BoolCond(&[FieldOp::ParcelableList(
                "android.app.servertransaction.ClientTransactionItem",
            )]), // mActivityCallbacks != null
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.content.AttributionSource",
        // `AttributionSource.writeToParcel` delegates to
        // `AttributionSourceState.writeToParcel`: a backpatched size int, then
        // pid, uid, packageName, attributionTag, a token binder,
        // renouncedPermissions and the `next` chain.
        fields: &[
            FieldOp::Int,   // size (backpatched)
            FieldOp::Int,   // pid
            FieldOp::Int,   // uid
            FieldOp::Str16, // packageName
            FieldOp::Str16, // attributionTag
            FieldOp::Binder,
            FieldOp::StringArray,
            FieldOp::TypedArray("android.content.AttributionSourceState"),
        ],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.content.AttributionSourceState",
        fields: &[
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::Str16,
            FieldOp::Binder,
            FieldOp::StringArray,
            FieldOp::TypedArray("android.content.AttributionSourceState"),
        ],
        verification: Verification::Curated,
    },
    // `com.android.internal.app.MessageSamplingConfig.writeToParcel`
    // (API 34 framework dex): `writeInt(mSampledOpCode)`,
    // `writeInt(mAcceptableLeftDistance)`, `writeLong(mExpirationTimeSinceBootMillis)`.
    ParcelableSpec {
        class: "com.android.internal.app.MessageSamplingConfig",
        fields: &[FieldOp::Int, FieldOp::Int, FieldOp::Long],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.content.SyncAdapterType",
        fields: &[
            FieldOp::Str16,
            FieldOp::Str16,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::Str16,
        ],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.accounts.Account",
        fields: &[FieldOp::Str16, FieldOp::Str16, FieldOp::Str16],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.accounts.AuthenticatorDescription",
        fields: &[
            FieldOp::Str16,
            FieldOp::Str16,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Byte,
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.net.Uri",
        // `Uri.writeToParcel`: an int type tag (StringUri=1, Opaque=2,
        // Hierarchical=3) followed by `writeString8(toString())`. Verified in
        // `.cache/boot/android-34/dex/framework/classes.dex`
        // (`Landroid/net/Uri$HierarchicalUri;->writeToParcel`).
        fields: &[FieldOp::Int, FieldOp::Str8],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.net.Uri$StringUri",
        fields: &[FieldOp::Int, FieldOp::Str8],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.net.Uri$OpaqueUri",
        fields: &[FieldOp::Int, FieldOp::Str8],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.net.Uri$HierarchicalUri",
        fields: &[FieldOp::Int, FieldOp::Str8],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.content.UriPermission",
        fields: &[
            FieldOp::Named("android.net.Uri"),
            FieldOp::Int,
            FieldOp::Long,
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.app.GrantedUriPermission",
        fields: &[FieldOp::Named("android.net.Uri"), FieldOp::Str16],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.app.job.JobInfo$TriggerContentUri",
        // `TriggerContentUri.writeToParcel` (API 34 framework dex): the Uri's
        // bare payload (`mUri.writeToParcel`), then `writeInt(mFlags)`.
        fields: &[FieldOp::Nested("android.net.Uri"), FieldOp::Int],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "com.android.internal.infra.AndroidFuture",
        fields: &[FieldOp::Int],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.view.accessibility.AccessibilityManager$ClientInfo",
        fields: &[FieldOp::Int],
        verification: Verification::Curated,
    },
    // `android.content.pm.ProviderInfoList.writeToParcel` (image
    // `classes.dex`): `allowSquashing()` (writes nothing), then
    // `writeTypedList(providers, flags)`, then `restoreAllowSquashing`. The old
    // `[StringArray]` spec described a class that has no string array at all;
    // no Raydo reply uses this codec yet (`atms` sends a null typed object), so
    // the wrong table was inert but wrong.
    ParcelableSpec {
        class: "android.content.pm.ProviderInfoList",
        fields: &[FieldOp::TypedList("android.content.pm.ProviderInfo")],
        verification: Verification::Full,
    },
    // `android.app.ProfilerInfo.writeToParcel`:
    //   writeString(profileFile)
    //   if (profileFd != null) { writeInt(1); profileFd.writeToParcel(...) }
    //   else writeInt(0)
    //   writeInt(samplingInterval); writeInt(autoStopProfiler ? 1 : 0);
    //   writeInt(streamingOutput ? 1 : 0); writeString(agent);
    //   writeBoolean(attachAgentDuringBind); writeInt(clockType);
    //   writeInt(profilerOutputVersion)
    ParcelableSpec {
        class: "android.app.ProfilerInfo",
        fields: &[
            FieldOp::Str16,
            FieldOp::Cond(&[FieldOp::Nested("android.os.ParcelFileDescriptor")]),
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::Bool,
            FieldOp::Int, // clockType
        ],
        verification: Verification::Full,
    },
    // `android.content.res.CompatibilityInfo.writeToParcel` (API 34):
    //   writeInt(mCompatibilityFlags); writeInt(applicationDensity);
    //   writeFloat(applicationScale); writeFloat(applicationInvertedScale)
    ParcelableSpec {
        class: "android.content.res.CompatibilityInfo",
        fields: &[FieldOp::Int, FieldOp::Int, FieldOp::Float, FieldOp::Float],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.content.AutofillOptions",
        fields: &[FieldOp::Int],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.content.ContentCaptureOptions",
        fields: &[FieldOp::Int],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.os.SharedMemory",
        fields: &[FieldOp::Int],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.app.assist.AssistStructure",
        fields: &[FieldOp::Int],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.app.assist.AssistContent",
        fields: &[FieldOp::Int],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.content.ContentValues",
        fields: &[FieldOp::Bundle],
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.view.inputmethod.ImeTracker$Token",
        fields: &[FieldOp::Int, FieldOp::Str16],
        verification: Verification::Curated,
    },
    // `android.app.ResultInfo.writeToParcel` (API 34):
    //   writeString(mResultWho); writeInt(mRequestCode); writeInt(mResultCode);
    //   if (mData != null) { writeInt(1); mData.writeToParcel(dest, flags); }
    //   else writeInt(0);
    ParcelableSpec {
        class: "android.app.ResultInfo",
        fields: &[
            FieldOp::Str16,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Cond(&[FieldOp::Nested("android.content.Intent")]),
        ],
        verification: Verification::Full,
    },
    // `android.os.PersistableBundle` is a `BaseBundle`: its wire payload is the
    // same `[length][magic][size][entries]` map as a `Bundle`, so the codec
    // reuses [`read_bundle`]/[`write_bundle`]. `Parcel.writePersistableBundle`
    // adds no marker (it writes the inner length directly, `-1` for null), so
    // the map layout is exactly the payload.
    ParcelableSpec {
        class: "android.os.PersistableBundle",
        fields: &[FieldOp::PersistableBundle],
        verification: Verification::Curated,
    },
    // `android.app.servertransaction.LaunchActivityItem.writeToParcel` (API 34).
    ParcelableSpec {
        class: "android.app.servertransaction.LaunchActivityItem",
        fields: &[
            FieldOp::Typed("android.content.Intent"),
            FieldOp::Int, // mIdent
            FieldOp::Typed("android.content.pm.ActivityInfo"),
            FieldOp::Typed("android.content.res.Configuration"),
            FieldOp::Typed("android.content.res.Configuration"),
            FieldOp::Int,                                 // mDeviceId
            FieldOp::Str16,                               // mReferrer
            FieldOp::Interface,                           // mVoiceInteractor
            FieldOp::Int,                                 // mProcState
            FieldOp::Bundle,                              // mState
            FieldOp::PersistableBundle,                   // mPersistentState
            FieldOp::TypedList("android.app.ResultInfo"), // mPendingResults
            FieldOp::TypedList("android.content.Intent"), // mPendingNewIntents
            FieldOp::Bundle,                              // mActivityOptions
            FieldOp::Bool,                                // mIsForward
            FieldOp::Typed("android.app.ProfilerInfo"),
            FieldOp::Binder,    // mAssistToken
            FieldOp::Interface, // mActivityClientController
            FieldOp::Binder,    // mShareableActivityToken
            FieldOp::Bool,      // mLaunchedFromBubble
            FieldOp::Binder,    // mTaskFragmentToken
        ],
        verification: Verification::Full,
    },
    // `PauseActivityItem.writeToParcel` (scanned from the **image's** framework
    // dex, `.cache/boot/android-34/dex/framework`): mFinished, mUserLeaving,
    // mConfigChanges, mDontReport, mAutoEnteringPip. `super.writeToParcel`
    // (`ActivityLifecycleItem`/`ClientTransactionItem`) writes nothing.
    ParcelableSpec {
        class: "android.app.servertransaction.PauseActivityItem",
        fields: &[
            FieldOp::Bool,
            FieldOp::Bool,
            FieldOp::Int,
            FieldOp::Bool,
            FieldOp::Bool,
        ],
        verification: Verification::Full,
    },
    // `StopActivityItem.writeToParcel`: one `writeInt(mConfigChanges)`. Textual
    // the android-14.0.0_r75 source is identical, and the image scan agrees: the
    // item has no `showWindow` on the wire (it is not a field of this image's
    // build), so the host must not write one.
    ParcelableSpec {
        class: "android.app.servertransaction.StopActivityItem",
        fields: &[FieldOp::Int],
        verification: Verification::Full,
    },
    // `ResumeActivityItem.writeToParcel`: mProcState, mUpdateProcState,
    // mIsForward, mShouldSendCompatFakeFocus.
    ParcelableSpec {
        class: "android.app.servertransaction.ResumeActivityItem",
        fields: &[FieldOp::Int, FieldOp::Bool, FieldOp::Bool, FieldOp::Bool],
        verification: Verification::Full,
    },
    // `ActivityRelaunchItem.writeToParcel`: pending results/new intents,
    // configChanges, `MergedConfiguration`, preserveWindow.
    ParcelableSpec {
        class: "android.app.servertransaction.ActivityRelaunchItem",
        fields: &[
            FieldOp::TypedList("android.app.ResultInfo"),
            FieldOp::TypedList("com.android.internal.content.ReferrerIntent"),
            FieldOp::Int, // mConfigChanges
            FieldOp::Typed("android.util.MergedConfiguration"),
            FieldOp::Bool, // mPreserveWindow
        ],
        verification: Verification::Full,
    },
    // MPROC6: the rest of the `ClientTransactionItem` / `ActivityLifecycleItem`
    // family, in the image's `writeToParcel` order (the scanner's call list for
    // each class is in `results/handoff/MPROC6/`). `PauseActivityItem` and
    // `StopActivityItem` are above (MPROC5 added them; one spec per class).
    //   DestroyActivityItem: mFinished, mConfigChanges.
    ParcelableSpec {
        class: "android.app.servertransaction.DestroyActivityItem",
        fields: &[FieldOp::Bool, FieldOp::Int],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.app.servertransaction.ConfigurationChangeItem",
        fields: &[
            FieldOp::Typed("android.content.res.Configuration"),
            FieldOp::Int,
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.view.KeyEvent",
        fields: &[
            FieldOp::Int,       // PARCEL_TOKEN_KEY_EVENT
            FieldOp::Int,       // mId
            FieldOp::Int,       // mDeviceId
            FieldOp::Int,       // mSource
            FieldOp::Int,       // mDisplayId
            FieldOp::ByteArray, // mHmac
            FieldOp::Int,       // mAction
            FieldOp::Int,       // mKeyCode
            FieldOp::Int,       // mRepeatCount
            FieldOp::Int,       // mMetaState
            FieldOp::Int,       // mScanCode
            FieldOp::Int,       // mFlags
            FieldOp::Long,      // mDownTime
            FieldOp::Long,      // mEventTime
            FieldOp::Str16,     // mCharacters
        ],
        verification: Verification::Full,
    },
    //   ActivityResultItem: writeTypedList(mResultInfoList).
    ParcelableSpec {
        class: "android.app.servertransaction.ActivityResultItem",
        fields: &[FieldOp::TypedList("android.app.ResultInfo")],
        verification: Verification::Full,
    },
    //   NewIntentItem: mResume, writeTypedList(mIntents) — the elements are
    //   `ReferrerIntent`s, not plain `Intent`s.
    ParcelableSpec {
        class: "android.app.servertransaction.NewIntentItem",
        fields: &[
            FieldOp::Bool,
            FieldOp::TypedList("com.android.internal.content.ReferrerIntent"),
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.app.servertransaction.TopResumedActivityChangeItem",
        fields: &[FieldOp::Bool],
        verification: Verification::Curated,
    },
    // `com.android.internal.content.ReferrerIntent.writeToParcel`: the
    // `Splice`/`Intent` payload (no presence marker), then the referrer
    // string. Curated rather than Full: the scanner's linear walk of a
    // subclass that calls `Intent.writeToParcel` on itself records only the
    // trailing `writeString`, so the order is pinned by the real-Java
    // differential (`tests/client_transaction_java.rs`) instead.
    ParcelableSpec {
        class: "com.android.internal.content.ReferrerIntent",
        fields: &[
            FieldOp::Nested("android.content.Intent"),
            FieldOp::Str16, // mReferrer
        ],
        verification: Verification::Curated,
    },
    // `android.window.ClientWindowFrames.writeToParcel`.
    ParcelableSpec {
        class: "android.window.ClientWindowFrames",
        fields: &[
            FieldOp::Nested("android.graphics.Rect"), // frame
            FieldOp::Nested("android.graphics.Rect"), // displayFrame
            FieldOp::Nested("android.graphics.Rect"), // parentFrame
            FieldOp::Typed("android.graphics.Rect"),  // attachedFrame
            FieldOp::Bool,                            // isParentFrameClippedByDisplayCutout
            FieldOp::Float,                           // compatScale
        ],
        verification: Verification::Full,
    },
    // `android.util.MergedConfiguration.writeToParcel`: three bare
    // `Configuration.writeToParcel` payloads.
    ParcelableSpec {
        class: "android.util.MergedConfiguration",
        fields: &[
            FieldOp::Nested("android.content.res.Configuration"),
            FieldOp::Nested("android.content.res.Configuration"),
            FieldOp::Nested("android.content.res.Configuration"),
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.graphics.Insets",
        fields: &[FieldOp::Int, FieldOp::Int, FieldOp::Int, FieldOp::Int],
        verification: Verification::Full,
    },
    // `android.view.InsetsSource.writeToParcel`.
    ParcelableSpec {
        class: "android.view.InsetsSource",
        fields: &[
            FieldOp::Int,                                               // mId
            FieldOp::Int,                                               // mType
            FieldOp::Nested("android.graphics.Rect"),                   // mFrame
            FieldOp::Cond(&[FieldOp::Nested("android.graphics.Rect")]), // mVisibleFrame
            FieldOp::Bool,                                              // mVisible
            FieldOp::Int,                                               // mFlags
            FieldOp::Bool,                                              // mInsetsRoundedCornerFrame
        ],
        verification: Verification::Full,
    },
    // `android.view.InsetsSourceControl.writeToParcel`.
    ParcelableSpec {
        class: "android.view.InsetsSourceControl",
        fields: &[
            FieldOp::Int,                                  // mId
            FieldOp::Int,                                  // mType
            FieldOp::Typed("android.view.SurfaceControl"), // mLeash
            FieldOp::Bool,                                 // mInitiallyVisible
            FieldOp::Typed("android.graphics.Point"),      // mSurfacePosition
            FieldOp::Typed("android.graphics.Insets"),     // mInsetsHint
            FieldOp::Bool,                                 // mSkipAnimationOnce
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.view.InsetsSourceControl$Array",
        fields: &[FieldOp::TypedArray("android.view.InsetsSourceControl")],
        verification: Verification::Full,
    },
    // `android.view.InsetsState.writeToParcel`: display frame, cutout wrapper,
    // rounded corners, privacy indicator bounds, display shape, then the
    // `mSources` sparse array as a count + `writeTypedObject` loop.
    ParcelableSpec {
        class: "android.view.InsetsState",
        fields: &[
            FieldOp::Nested("android.graphics.Rect"),
            FieldOp::Nested("android.view.DisplayCutout$ParcelableWrapper"),
            FieldOp::Typed("android.view.RoundedCorners"),
            FieldOp::Nested("android.graphics.Rect"),
            FieldOp::Typed("android.view.PrivacyIndicatorBounds"),
            FieldOp::Typed("android.view.DisplayShape"),
            FieldOp::CountedTyped("android.view.InsetsSource"),
        ],
        verification: Verification::Full,
    },
    // `RoundedCorners.writeToParcel`: an int marker, then (only when not
    // `NO_ROUNDED_CORNERS`) a `writeTypedArray` of corners.
    ParcelableSpec {
        class: "android.view.RoundedCorner",
        fields: &[FieldOp::Int, FieldOp::Int, FieldOp::Int, FieldOp::Int],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.view.RoundedCorners",
        fields: &[FieldOp::Cond(&[FieldOp::TypedArray(
            "android.view.RoundedCorner",
        )])],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.view.PrivacyIndicatorBounds",
        fields: &[FieldOp::TypedArray("android.graphics.Rect"), FieldOp::Int],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.view.DisplayShape",
        fields: &[
            FieldOp::Str8,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Float,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Float,
        ],
        verification: Verification::Full,
    },
    // `DisplayCutout$ParcelableWrapper.writeToParcel` delegates to the static
    // `writeCutoutToParcel`, which the scanner records as one nested write.
    ParcelableSpec {
        class: "android.view.DisplayCutout$ParcelableWrapper",
        fields: &[FieldOp::Nested("android.view.DisplayCutout")],
        verification: Verification::Full,
    },
    // `writeCutoutToParcel` (`DisplayCutout$ParcelableWrapper`) writes `-1` for
    // null, `0` for `NO_CUTOUT`, otherwise `1` followed by the safe insets, the
    // bounding rects, the waterfall insets and the path-parser info. The
    // private static helper is not a `writeToParcel` method, so the DEX
    // scanner cannot verify this table; the layout is transcribed from
    // `classes4.dex:Landroid/view/DisplayCutout$ParcelableWrapper;`:
    // `readCutoutFromParcel` (`0x192ac4`) reads
    //
    //   int variant  (-1 null / 0 NO_CUTOUT / else present)
    //   readTypedObject(Rect)          safe insets
    //   `new Rect[4]` + readTypedArray(mBounds rects)
    //   readTypedObject(Insets)        waterfall insets
    //   int,int,int,int, float, String16, int, float, float
    //
    // **The image writes no `mSideOverrides` int array** (`android-14.0.0_r75`
    // does), and the bounds array is not `createTypedArray`: the reader
    // preallocates `Rect[4]`, so `Parcel.readTypedArray` throws
    // `RuntimeException("bad array lengths")` unless the wire count is exactly
    // 4. Both facts are image-only; the tag transcription is wrong for this
    // build.
    ParcelableSpec {
        class: "android.view.DisplayCutout",
        fields: &[FieldOp::Cond(&[
            FieldOp::Typed("android.graphics.Rect"),      // mSafeInsets
            FieldOp::TypedArray("android.graphics.Rect"), // mBounds rects
            FieldOp::Typed("android.graphics.Insets"),    // mWaterfallInsets
            FieldOp::Int,                                 // displayWidth
            FieldOp::Int,                                 // displayHeight
            FieldOp::Int,                                 // physicalDisplayWidth
            FieldOp::Int,                                 // physicalDisplayHeight
            FieldOp::Float,                               // density
            FieldOp::Str16,                               // cutoutSpec
            FieldOp::Int,                                 // rotation
            FieldOp::Float,                               // scale
            FieldOp::Float,                               // physicalPixelDisplaySizeRatio
        ])],
        verification: Verification::Curated,
    },
    // W26: `IActivityManager.handleApplicationWtf` carries an
    // `ApplicationErrorReport$ParcelableCrashInfo`, which has no
    // `writeToParcel` of its own — it inherits `CrashInfo`'s
    // (`ParcelableCrashInfo` is a `Parcelable` wrapper). Field order read from
    // the image's `classes.dex`,
    // `Landroid/app/ApplicationErrorReport$CrashInfo;->writeToParcel`:
    //
    //   writeString(exceptionHandlerClassName)
    //   writeString(exceptionClassName)
    //   writeString(exceptionMessage)
    //   writeString(throwFileName)
    //   writeString(throwClassName)
    //   writeString(throwMethodName)
    //   writeInt(throwLineNumber)
    //   writeString(stackTrace)
    //   writeString(crashTag)          <- API 34 only (not in older tags)
    //
    // `readFromParcel` (`CrashInfo(Parcel)`, same dex) mirrors it field for
    // field, so the wire is order-exact and has no presence markers.
    ParcelableSpec {
        class: "android.app.ApplicationErrorReport$ParcelableCrashInfo",
        fields: &[
            FieldOp::Str16, // exceptionHandlerClassName
            FieldOp::Str16, // exceptionClassName
            FieldOp::Str16, // exceptionMessage
            FieldOp::Str16, // throwFileName
            FieldOp::Str16, // throwClassName
            FieldOp::Str16, // throwMethodName
            FieldOp::Int,   // throwLineNumber
            FieldOp::Str16, // stackTrace
            FieldOp::Str16, // crashTag
        ],
        verification: Verification::Curated,
    },
    // W28: `android.content.IntentFilter` — the argument of
    // `IActivityManager.registerReceiver[WithFeature]` (codes 18/19). Read from
    // the **image's** `classes.dex`,
    // `Landroid/content/IntentFilter;->writeToParcel(Landroid/os/Parcel;I)V`
    // (and mirrored by `-><init>(Landroid/os/Parcel;)V`, which reads it back
    // with `readStringList`/`readInt`/`PatternMatcher(Parcel)`):
    //
    //   writeStringArray(mActions.toArray())                // count + String16s
    //   if (mCategories != null) { writeInt(1); writeStringList(mCategories); }
    //   else                                writeInt(0);
    //   ... the same presence+list pair for mDataSchemes, mStaticDataTypes,
    //       mDataTypes and mMimeGroups (this build has both type lists and
    //       mime groups; the r75 tag does not)
    //   writeInt(N), each PatternMatcher.writeToParcel(dest, flags) for
    //       mDataSchemeSpecificParts (N = 0 for null or empty)
    //   writeInt(N), each IntentFilter$AuthorityEntry.writeToParcel(dest) for
    //       mDataAuthorities (N = 0 for null or empty)
    //   writeInt(N), each PatternMatcher.writeToParcel(dest, flags) for
    //       mDataPaths (N = 0 for null or empty)
    //   writeInt(mPriority)
    //   writeInt(mHasStaticPartialTypes)        // boolean written as int
    //   writeInt(mHasDynamicPartialTypes)
    //   writeInt(getAutoVerify())
    //   writeInt(mInstantAppVisibility)
    //   writeInt(mOrder)
    //   if (mExtras != null) { writeInt(1); mExtras.writeToParcel(dest, flags); }
    //   else                 writeInt(0);
    //
    // There is no required permission, title or group id on this wire (the tag
    // has them; the image does not). `writeStringArray` and `writeStringList`
    // share one wire shape, so the action array and the optional lists are the
    // same `int count` + `String16` sequence. The three pattern/authority lists
    // have no presence marker: the image bytecode jumps around a single
    // `writeInt(size)` in both the null and the non-null branch
    // (classes.dex `IntentFilter.writeToParcel` 0x0063-0x00c3).
    ParcelableSpec {
        class: "android.os.PatternMatcher",
        fields: &[
            FieldOp::Str16,    // mPattern (writeString)
            FieldOp::Int,      // mType
            FieldOp::IntArray, // mParsedPattern
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.content.IntentFilter$AuthorityEntry",
        fields: &[
            FieldOp::Str16, // mOrigHost (writeString)
            FieldOp::Str16, // mHost (writeString)
            FieldOp::Int,   // mWild (boolean as int)
            FieldOp::Int,   // mPort
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.content.IntentFilter",
        fields: &[
            FieldOp::StringArray,                  // mActions
            FieldOp::Cond(&[FieldOp::StringList]), // mCategories
            FieldOp::Cond(&[FieldOp::StringList]), // mDataSchemes
            FieldOp::Cond(&[FieldOp::StringList]), // mStaticDataTypes
            FieldOp::Cond(&[FieldOp::StringList]), // mDataTypes
            FieldOp::Cond(&[FieldOp::StringList]), // mMimeGroups
            FieldOp::CountedNested("android.os.PatternMatcher"),
            FieldOp::CountedNested("android.content.IntentFilter$AuthorityEntry"),
            FieldOp::CountedNested("android.os.PatternMatcher"),
            FieldOp::Int,                                 // mPriority
            FieldOp::Int,                                 // mHasStaticPartialTypes
            FieldOp::Int,                                 // mHasDynamicPartialTypes
            FieldOp::Int,                                 // getAutoVerify()
            FieldOp::Int,                                 // mInstantAppVisibility
            FieldOp::Int,                                 // mOrder
            FieldOp::Cond(&[FieldOp::PersistableBundle]), // mExtras
        ],
        verification: Verification::Full,
    },
    // ---- K2/R3: read-only query replies -------------------------------------
    ParcelableSpec {
        class: "android.app.ActivityManager$MemoryInfo",
        fields: &[
            FieldOp::Long, // availMem
            FieldOp::Long, // totalMem
            FieldOp::Long, // threshold
            FieldOp::Long, // advertisedMem
            FieldOp::Int,  // lowMemory
            FieldOp::Long, // hiddenAppThreshold
            FieldOp::Long, // secondaryServerThreshold
            FieldOp::Long, // visibleAppThreshold
            FieldOp::Long, // foregroundAppThreshold
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.os.Debug$MemoryInfo",
        fields: &[
            FieldOp::Int, FieldOp::Int, FieldOp::Int, FieldOp::Int, FieldOp::Int, FieldOp::Int,
            FieldOp::Int, FieldOp::Int, FieldOp::Int, FieldOp::Int, FieldOp::Int, FieldOp::Int,
            FieldOp::Int, FieldOp::Int, FieldOp::Int, FieldOp::Int, FieldOp::Int, FieldOp::Int,
            FieldOp::Int, FieldOp::Int, FieldOp::Int, FieldOp::Int, FieldOp::Int, FieldOp::Int,
            FieldOp::Int, FieldOp::Int, FieldOp::Int, FieldOp::Int, FieldOp::IntArray,
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.content.pm.InstallSourceInfo",
        fields: &[
            FieldOp::Str16, // initiatingPackageName
            FieldOp::Named("android.content.pm.SigningInfo"),
            FieldOp::Str16, // originatingPackageName
            FieldOp::Str16, // localPackageName
            FieldOp::Str8,  // packageSource
            FieldOp::Int,   // initiatingPackageSigningInfo
        ],
        verification: Verification::Prefix,
    },
    ParcelableSpec {
        class: "android.net.Network",
        fields: &[FieldOp::Int],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.os.Messenger",
        fields: &[FieldOp::Binder],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.app.job.JobParameters",
        fields: &[
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::PersistableBundle,
            FieldOp::Bundle,
            FieldOp::Cond(&[FieldOp::Nested("android.content.ClipData"), FieldOp::Int]),
            FieldOp::Binder,
            FieldOp::Int,
            FieldOp::Bool,
            FieldOp::Bool,
            FieldOp::TypedArray("android.net.Uri"),
            FieldOp::StringArray,
            FieldOp::Cond(&[FieldOp::Nested("android.net.Network")]),
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Str16,
        ],
        verification: Verification::Full,
    },
    // ---- NET1: connectivity (API-34 `ConnectivityManager` wire) ------------
    //
    // `NetworkCapabilities.writeToParcel` (packages/modules/Connectivity,
    // android-14.0.0_r75, bytecode in
    // `dex/framework-connectivity/classes.dex`) writes:
    //
    // ```text
    // writeLong ×3, writeInt ×2, writeParcelable ×2, writeInt,
    // writeParcelableArraySet(mUids), writeIntArray, writeString, writeBoolean,
    // writeIntArray, writeInt ×2, writeString, writeIntArray, writeTypedList,
    // writeInt
    // ```
    //
    // `writeParcelableArraySet` is a private helper (`writeInt(size)` then a
    // `writeParcelable` per element) and the oracle now inlines it, which is
    // [`FieldOp::Counted`]. The two nullable `Parcelable` fields are
    // `writeParcelable` — a `null` one writes only the `null` class-name
    // string, but the field must not be modelled as a bare `writeString` or the
    // next real writer change (a non-null specifier) desynchronises silently.
    // `mUnderlyingNetworks` is `writeTypedList` (surfaces in the scan) and its
    // `null` encoding is `writeInt(-1)`, which [`FieldOp::TypedList`] writes.
    ParcelableSpec {
        class: "android.net.NetworkCapabilities",
        fields: &[
            FieldOp::Long, // mNetworkCapabilities & ALL_VALID_CAPABILITIES
            FieldOp::Long, // mForbiddenNetworkCapabilities
            FieldOp::Long, // mTransportTypes & ALL_VALID_TRANSPORTS
            FieldOp::Int,  // mLinkUpBandwidthKbps
            FieldOp::Int,  // mLinkDownBandwidthKbps
            FieldOp::Named("android.net.NetworkSpecifier"), // mNetworkSpecifier
            FieldOp::Named("android.net.TransportInfo"), // mTransportInfo
            FieldOp::Int,  // mSignalStrength
            FieldOp::Counted(&[FieldOp::Named("android.net.UidRange")]), // mUids ArraySet
            FieldOp::IntArray, // mAllowedUids
            FieldOp::Str16, // mSSID
            FieldOp::Bool, // mPrivateDnsBroken
            FieldOp::IntArray, // administrator uids
            FieldOp::Int,  // mOwnerUid
            FieldOp::Int,  // mRequestorUid
            FieldOp::Str16, // mRequestorPackageName
            FieldOp::IntArray, // mSubIds
            FieldOp::TypedList("android.net.Network"), // mUnderlyingNetworks
            FieldOp::Int,  // mEnterpriseId & ALL_VALID_ENTERPRISE_IDS
        ],
        verification: Verification::Full,
    },
    // `NetworkRequest.writeToParcel`: the capabilities (a bare payload, no
    // class-name prefix), the legacy type, the request id and the `Type` name
    // (`Type.valueOf(readString())` in the creator).
    ParcelableSpec {
        class: "android.net.UidRange",
        fields: &[FieldOp::Int, FieldOp::Int],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.net.NetworkRequest",
        fields: &[
            FieldOp::Nested("android.net.NetworkCapabilities"),
            FieldOp::Int,   // legacyType
            FieldOp::Int,   // requestId
            FieldOp::Str16, // type.name()
        ],
        verification: Verification::Full,
    },
    // `LinkProperties.writeToParcel` (android-14.0.0_r75, bytecode in
    // `dex/framework-connectivity/classes.dex`): interface name, three address
    // lists (each `writeInt(count)` then a `writeParcelable`/`writeAddress` per
    // element; the helpers are inlined by the oracle now), the private-DNS
    // facts, domains, the dhcp server address, MTU, TCP buffer sizes, the route
    // list, the nullable HTTP proxy (a `writeByte` marker), the nullable NAT64
    // prefix, the stacked links (`writeList`), wake-on-LAN and the two
    // captive-portal parcelables.
    //
    // Raydo's network carries no address list (the sandbox has no interface to
    // describe), so every list is an explicit `0`/`-1` count, never a fabricated
    // address. `writeAddress` writes `writeByteArray`, then (for an IPv6
    // address) `writeBoolean` + `writeInt`; the oracle's collapsed loop body is
    // [`FieldOp::Counted`] over exactly those three ops.
    ParcelableSpec {
        class: "android.net.LinkProperties",
        fields: &[
            FieldOp::Str16,                                                       // interface name
            FieldOp::Counted(&[FieldOp::Named("android.net.LinkAddress")]),       // mLinkAddresses
            FieldOp::Counted(&[FieldOp::ByteArray, FieldOp::Bool, FieldOp::Int]), // mDnses
            // mValidatedPrivateDnses
            FieldOp::Counted(&[FieldOp::ByteArray, FieldOp::Bool, FieldOp::Int]),
            FieldOp::Bool,  // usePrivateDns
            FieldOp::Str16, // privateDnsServerName
            // mPcscfs
            FieldOp::Counted(&[FieldOp::ByteArray, FieldOp::Bool, FieldOp::Int]),
            FieldOp::Str16,                                                // domains
            FieldOp::Address, // dhcp server address (writeAddress, IPv4)
            FieldOp::Int,     // mtu
            FieldOp::Str16,   // tcpBufferSizes
            FieldOp::Counted(&[FieldOp::Named("android.net.RouteInfo")]), // mRoutes
            FieldOp::ByteCond(&[FieldOp::Named("android.net.ProxyInfo")]), // mHttpProxy
            FieldOp::Named("android.net.IpPrefix"), // nat64Prefix
            FieldOp::ValueList, // mStackedLinks (`writeList`)
            FieldOp::Bool,    // wakeOnLanSupported
            FieldOp::Named("android.net.CaptivePortalApiUrl"), // mCaptivePortalApiUrl
            FieldOp::Named("android.net.CaptivePortalData"), // mCaptivePortalData
        ],
        verification: Verification::Full,
    },
    // ---- MODFILL: `net.wifi` (framework-wifi / framework-connectivity) --------
    //
    // These classes live in jars the codec audit's `dex/framework` directory
    // does not contain, so `codec_field_orders_match_the_framework_dex` never
    // sees them; `tests/wifi_module.rs` scans them across every boot-classpath
    // jar (`Scanner::write_to_parcel_boot`) and pins the call sequence.
    //
    // `WifiSsid.writeToParcel`: `writeByteArray(mBytes)`.
    ParcelableSpec {
        class: "android.net.wifi.WifiSsid",
        fields: &[FieldOp::ByteArray],
        verification: Verification::Full,
    },
    // `SupplicantState.writeToParcel` of the image: `writeString(name())` (not
    // the ordinal — the reader is `valueOf(in.readString())`; the first draft
    // of this row wrote an int and the dex scan caught it).
    ParcelableSpec {
        class: "android.net.wifi.SupplicantState",
        fields: &[FieldOp::Str16],
        verification: Verification::Full,
    },
    // `DhcpInfo.writeToParcel`: seven ints.
    ParcelableSpec {
        class: "android.net.DhcpInfo",
        fields: &[
            FieldOp::Int, // ipAddress
            FieldOp::Int, // gateway
            FieldOp::Int, // netmask
            FieldOp::Int, // dns1
            FieldOp::Int, // dns2
            FieldOp::Int, // serverAddress
            FieldOp::Int, // leaseDuration
        ],
        verification: Verification::Full,
    },
    // `WifiInfo.writeToParcel` of the **image** (API 34). The AOSP `main`
    // source in the reference cache also writes `mVendorData` (`writeList`) as
    // the last field; the image's own dex does not, and the image is
    // authoritative (docs/ENGINEERING_POLICY.md).
    ParcelableSpec {
        class: "android.net.wifi.WifiInfo",
        fields: &[
            FieldOp::Int,                               // mNetworkId
            FieldOp::Int,                               // mRssi
            FieldOp::Int,                               // mLinkSpeed
            FieldOp::Int,                               // mTxLinkSpeed
            FieldOp::Int,                               // mRxLinkSpeed
            FieldOp::Int,                               // mFrequency
            FieldOp::ByteCond(&[FieldOp::ByteArray]),   // mIpAddress
            FieldOp::Cond(&[FieldOp::Nested("android.net.wifi.WifiSsid")]), // mWifiSsid
            FieldOp::Str16,                             // mBSSID
            FieldOp::Str16,                             // mMacAddress
            FieldOp::Int,                               // mMeteredHint
            FieldOp::Int,                               // mEphemeral
            FieldOp::Int,                               // mTrusted
            FieldOp::Int,                               // mOemPaid
            FieldOp::Int,                               // mOemPrivate
            FieldOp::Int,                               // mCarrierMerged
            FieldOp::Int,                               // score
            FieldOp::Bool,                              // mIsUsable
            FieldOp::Long,                              // txSuccess
            FieldOp::Double,                            // mSuccessfulTxPacketsPerSecond
            FieldOp::Long,                              // txRetries
            FieldOp::Double,                            // mTxRetriedTxPacketsPerSecond
            FieldOp::Long,                              // txBad
            FieldOp::Double,                            // mLostTxPacketsPerSecond
            FieldOp::Long,                              // rxSuccess
            FieldOp::Double,                            // mSuccessfulRxPacketsPerSecond
            FieldOp::Nested("android.net.wifi.SupplicantState"), // mSupplicantState
            FieldOp::Int,                               // mOsuAp
            FieldOp::Str16,                             // mRequestingPackageName
            FieldOp::Str16,                             // mFqdn
            FieldOp::Str16,                             // mProviderFriendlyName
            FieldOp::Int,                               // mWifiStandard
            FieldOp::Int,                               // mMaxSupportedTxLinkSpeed
            FieldOp::Int,                               // mMaxSupportedRxLinkSpeed
            FieldOp::Str16,                             // mPasspointUniqueId
            FieldOp::Int,                               // mSubscriptionId
            FieldOp::TypedList("android.net.wifi.ScanResult$InformationElement"), // mInformationElements
            FieldOp::Int,                               // mIsPrimary (SdkLevel.isAtLeastS)
            FieldOp::Int,                               // mSecurityType
            FieldOp::Int,                               // mRestricted
            FieldOp::Str16,                             // mNetworkKey
            FieldOp::Named("android.net.MacAddress"),   // mApMldMacAddress
            FieldOp::Int,                               // mApMloLinkId
            FieldOp::TypedList("android.net.wifi.MloLink"), // mAffiliatedMloLinks
            FieldOp::Bool,                              // mApTidToLinkMappingNegotiationSupported
        ],
        verification: Verification::Full,
    },
    // `ScanResult.writeToParcel` of the image (the anqp/radio-chain loops write
    // only their count here: Raydo carries none).
    ParcelableSpec {
        class: "android.net.wifi.ScanResult",
        fields: &[
            FieldOp::Cond(&[FieldOp::Nested("android.net.wifi.WifiSsid")]), // wifiSsid
            FieldOp::Str16, // SSID
            FieldOp::Str16, // BSSID
            FieldOp::Long,  // hessid
            FieldOp::Int,   // anqpDomainId
            FieldOp::Str16, // capabilities
            FieldOp::Int,   // level
            FieldOp::Int,   // frequency
            FieldOp::Long,  // timestamp
            FieldOp::Int,   // distanceCm
            FieldOp::Int,   // distanceSdCm
            FieldOp::Int,   // channelWidth
            FieldOp::Int,   // centerFreq0
            FieldOp::Int,   // centerFreq1
            FieldOp::Int,   // mWifiStandard
            FieldOp::Long,  // seen
            FieldOp::Int,   // untrusted
            FieldOp::Int,   // numUsage
            FieldOp::Str16, // venueName
            FieldOp::Str16, // operatorFriendlyName
            FieldOp::Long,  // flags
            FieldOp::TypedArray("android.net.wifi.ScanResult$InformationElement"), // informationElements
            FieldOp::Counted(&[FieldOp::Str16]), // anqpLines
            FieldOp::Counted(&[
                FieldOp::Int,
                FieldOp::Int,
                FieldOp::Int,
                FieldOp::ByteArray,
            ]), // anqpElements (vendor id, element id, payload length, payload)
            FieldOp::Counted(&[FieldOp::Int, FieldOp::Int]), // radioChainInfos
            FieldOp::Str16, // ifaceName
            FieldOp::Named("android.net.MacAddress"), // mApMldMacAddress
            FieldOp::Int,   // mApMloLinkId
            FieldOp::TypedList("android.net.wifi.MloLink"), // mAffiliatedMloLinks
        ],
        verification: Verification::Full,
    },
    // ---- MODFILL: `media.session` (framework `android.media`) ------------------
    // `MediaMetadata.writeToParcel`: `writeBundle(mBundle)`, `writeInt(limit)`.
    ParcelableSpec {
        class: "android.media.MediaMetadata",
        fields: &[FieldOp::Bundle, FieldOp::Int],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.media.session.MediaSession$Token",
        fields: &[
            FieldOp::Int,    // mUid
            FieldOp::Binder, // mBinder (ISessionController)
        ],
        verification: Verification::Full,
    },
    // `PlaybackState.writeToParcel` (image order: state, position, speed,
    // updateTime, bufferedPosition, actions, customActions, activeItemId,
    // errorMessage, extras).
    ParcelableSpec {
        class: "android.media.session.PlaybackState",
        fields: &[
            FieldOp::Int,    // mState
            FieldOp::Long,   // mPosition
            FieldOp::Float,  // mSpeed
            FieldOp::Long,   // mUpdateTime
            FieldOp::Long,   // mBufferedPosition
            FieldOp::Long,   // mActions
            FieldOp::TypedList("android.media.session.PlaybackState$CustomAction"),
            FieldOp::Long,   // mActiveItemId
            FieldOp::CharSequence, // mErrorMessage
            FieldOp::Bundle, // mExtras
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.media.session.PlaybackState$CustomAction",
        fields: &[
            FieldOp::Str16,        // mAction
            FieldOp::CharSequence, // mName
            FieldOp::Int,          // mIcon
            FieldOp::Bundle,       // mExtras
        ],
        verification: Verification::Full,
    },
    // `NetworkInfo.writeToParcel` (the deprecated query replies).
    ParcelableSpec {
        class: "android.net.NetworkInfo",
        fields: &[
            FieldOp::Int,   // mNetworkType
            FieldOp::Int,   // mSubtype
            FieldOp::Str16, // mTypeName
            FieldOp::Str16, // mSubtypeName
            FieldOp::Str16, // mState.name()
            FieldOp::Str16, // mDetailedState.name()
            FieldOp::Int,   // mIsFailover
            FieldOp::Int,   // mIsAvailable
            FieldOp::Int,   // mIsRoaming
            FieldOp::Str16, // mReason
            FieldOp::Str16, // mExtraInfo
        ],
        verification: Verification::Full,
    },
    // ---- K2/R2: notification channel + group (API-34 image layout) ----------
    //
    // Transcribed from the image's `NotificationChannel(Parcel)` constructor
    // (`classes.dex`), which is the reader every consumer uses. Every nullable
    // member is `writeByte(0|1)` + payload, never `writeInt`.
    ParcelableSpec {
        class: "android.app.NotificationChannel",
        fields: &[
            FieldOp::ByteCond(&[FieldOp::Str16]),                     // id
            FieldOp::ByteCond(&[FieldOp::Str16]),                     // name
            FieldOp::ByteCond(&[FieldOp::Str16]),                     // description
            FieldOp::Int,                                             // importance
            FieldOp::Byte,                                            // bypassDnd
            FieldOp::Int,                                             // lockscreenVisibility
            FieldOp::ByteCond(&[FieldOp::Nested("android.net.Uri")]), // sound
            FieldOp::Byte,                                            // lights
            FieldOp::LongArray,                                       // vibrationPattern
            FieldOp::Int,                                             // userLockedFields
            FieldOp::Byte,                                            // userVisibleTaskShown
            FieldOp::Byte,                                            // vibrationEnabled
            FieldOp::Byte,                                            // showBadge
            FieldOp::Byte,                                            // deleted
            FieldOp::ByteCond(&[FieldOp::Str16]),                     // group
            FieldOp::Cond(&[FieldOp::Nested("android.media.AudioAttributes")]),
            FieldOp::Int,   // lightColor
            FieldOp::Bool,  // blockableSystem
            FieldOp::Int,   // allowBubbles
            FieldOp::Int,   // originalImportance
            FieldOp::Str16, // parentId
            FieldOp::Str16, // conversationId
            FieldOp::Bool,  // demoted
            FieldOp::Bool,  // importantConvo
            FieldOp::Long,  // deletedTime
            FieldOp::Bool,  // importanceLockedDefaultApp
        ],
        verification: Verification::Prefix,
    },
    ParcelableSpec {
        class: "android.app.NotificationChannelGroup",
        fields: &[
            FieldOp::ByteCond(&[FieldOp::Str16]), // id
            FieldOp::ByteCond(&[FieldOp::Str16]), // name
            FieldOp::ByteCond(&[FieldOp::Str16]), // description
            FieldOp::ByteCond(&[FieldOp::Named("android.content.pm.ParceledListSlice")]),
            FieldOp::Bool, // blocked
            FieldOp::Int,  // userLockedFields
        ],
        verification: Verification::Prefix,
    },
    // ---- K2/R1: the single-user emulated volume ----------------------------
    //
    // `StorageVolume.writeToParcel` (image `classes3.dex`): four string8s, five
    // booleans-as-int, the max file size long, the owner UserHandle written by
    // `writeParcelable` (class name + int), the nullable UUID (int presence +
    // string8), then the fsUuid and state string8s.
    // `LinkAddress.writeToParcel`: the raw address bytes, prefix length, flags,
    // scope, then the two lifetimes (`LIFETIME_UNKNOWN` = -1 when unset).
    ParcelableSpec {
        class: "android.net.LinkAddress",
        fields: &[
            FieldOp::ByteArray, // address.getAddress()
            FieldOp::Int,       // prefixLength
            FieldOp::Int,       // flags (OsConstants.IFA_F_*)
            FieldOp::Int,       // scope (RT_SCOPE_*)
            FieldOp::Long,      // deprecationTime
            FieldOp::Long,      // expirationTime
        ],
        verification: Verification::Full,
    },
    // `RouteInfo.writeToParcel`: destination `IpPrefix` (writeParcelable),
    // gateway bytes, interface, type, MTU.
    ParcelableSpec {
        class: "android.net.RouteInfo",
        fields: &[
            FieldOp::Named("android.net.IpPrefix"), // destination
            FieldOp::ByteArray,                     // gateway (null for an on-link route)
            FieldOp::Str16,                         // mInterface
            FieldOp::Int,                           // mType (RTN_UNICAST = 1)
            FieldOp::Int,                           // mMtu
        ],
        verification: Verification::Full,
    },
    // `IpPrefix.writeToParcel`: address bytes + prefix length.
    ParcelableSpec {
        class: "android.net.IpPrefix",
        fields: &[FieldOp::ByteArray, FieldOp::Int],
        verification: Verification::Full,
    },
    // `StatusBarNotification.writeToParcel` (`StatusBarNotification.java:230-257`).
    ParcelableSpec {
        class: "android.service.notification.StatusBarNotification",
        fields: &[
            FieldOp::Str16,
            FieldOp::Str16,
            FieldOp::Int,
            FieldOp::Cond(&[FieldOp::Str16]),
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Nested("android.app.Notification"),
            FieldOp::Nested("android.os.UserHandle"),
            FieldOp::Long,
            FieldOp::Cond(&[FieldOp::Str16]),
            FieldOp::Cond(&[FieldOp::Int]),
        ],
        verification: Verification::Curated,
    },
    // ---- MODNOTIF3: the posted notification and its action -----------------
    //
    // `Notification.writeToParcel` installs a `PendingIntent` marshaling
    // listener, calls `writeToParcelImpl` and then writes the collected
    // `allPendingIntents` ArraySet **last**
    // (`base/core/java/android/app/Notification.java:3156-3190`). Every
    // nullable member of `writeToParcelImpl` (`:3193-3360`) is an `int`
    // presence marker followed by the payload; a `PendingIntent` writes only a
    // strong binder (`PendingIntent.java:1500`), so the five intent fields are
    // `Cond(&[Binder])`.
    //
    // The trailing `writeArraySet` is modelled as [`FieldOp::ArraySet`]: a
    // count (`-1` for null) plus one `writeValue` per collected
    // `PendingIntent`, which is exactly what the framework writes when the
    // notification carries a `PendingIntent`.
    ParcelableSpec {
        class: "android.app.Notification",
        fields: &[
            FieldOp::Int,                                                       // version (1)
            FieldOp::Binder,                                                    // mAllowlistToken
            FieldOp::Long,                                                      // when
            FieldOp::Long,                                                      // creationTime
            FieldOp::Cond(&[FieldOp::Icon]),                                    // mSmallIcon
            FieldOp::Int,                                                       // number
            FieldOp::Cond(&[FieldOp::Nested("android.app.PendingIntent")]),     // contentIntent
            FieldOp::Cond(&[FieldOp::Nested("android.app.PendingIntent")]),     // deleteIntent
            FieldOp::Cond(&[FieldOp::CharSequence]),                            // tickerText
            FieldOp::Cond(&[FieldOp::Nested("android.widget.RemoteViews")]),    // tickerView
            FieldOp::Cond(&[FieldOp::Nested("android.widget.RemoteViews")]),    // contentView
            FieldOp::Cond(&[FieldOp::Icon]),                                    // mLargeIcon
            FieldOp::Int,                                                       // defaults
            FieldOp::Int,                                                       // flags
            FieldOp::Cond(&[FieldOp::Nested("android.net.Uri")]),               // sound
            FieldOp::Int,                                                       // audioStreamType
            FieldOp::Cond(&[FieldOp::Nested("android.media.AudioAttributes")]), // audioAttributes
            FieldOp::LongArray,                                                 // vibrate
            FieldOp::Int,                                                       // ledARGB
            FieldOp::Int,                                                       // ledOnMS
            FieldOp::Int,                                                       // ledOffMS
            FieldOp::Int,                                                       // iconLevel
            FieldOp::Cond(&[FieldOp::Nested("android.app.PendingIntent")]),     // fullScreenIntent
            FieldOp::Int,                                                       // priority
            FieldOp::Str8,                                                      // category
            FieldOp::Str8,                                                      // mGroupKey
            FieldOp::Str8,                                                      // mSortKey
            FieldOp::Bundle, // extras (android.title / android.text / ...)
            FieldOp::TypedArray("android.app.Notification$Action"), // actions
            FieldOp::Cond(&[FieldOp::Nested("android.widget.RemoteViews")]), // bigContentView
            FieldOp::Cond(&[FieldOp::Nested("android.widget.RemoteViews")]), // headsUpContentView
            FieldOp::Int,    // visibility
            FieldOp::Cond(&[FieldOp::Nested("android.app.Notification")]), // publicVersion
            FieldOp::Int,    // color
            FieldOp::Cond(&[FieldOp::Str8]), // mChannelId
            FieldOp::Long,   // mTimeout
            FieldOp::Cond(&[FieldOp::Str8]), // mShortcutId
            FieldOp::Cond(&[FieldOp::Nested("android.os.LocusId")]), // mLocusId
            FieldOp::Int,    // mBadgeIcon
            FieldOp::Cond(&[FieldOp::CharSequence]), // mSettingsText
            FieldOp::Int,    // mGroupAlertBehavior
            FieldOp::Cond(&[FieldOp::Nested("android.app.Notification$BubbleMetadata")]), // mBubbleMetadata
            FieldOp::Bool,     // mAllowSystemGeneratedContextualActions
            FieldOp::Int,      // mFgsDeferBehavior
            FieldOp::ArraySet, // allPendingIntents (ArraySet<PendingIntent>)
        ],
        verification: Verification::Full,
    },
    // `Notification$Action.writeToParcel` (`Notification.java:2444-2466`): the
    // optional icon, the title (TextUtils), the optional `actionIntent`, the
    // extras bundle, the typed `RemoteInput` array and four flags.
    ParcelableSpec {
        class: "android.app.Notification$Action",
        fields: &[
            FieldOp::Cond(&[FieldOp::Icon]), // icon
            FieldOp::CharSequence,           // title
            FieldOp::Cond(&[FieldOp::Nested("android.app.PendingIntent")]), // actionIntent
            FieldOp::Bundle,                 // mExtras
            FieldOp::TypedArray("android.app.RemoteInput"), // mRemoteInputs
            FieldOp::Int,                    // mAllowGeneratedReplies
            FieldOp::Int,                    // mSemanticAction
            FieldOp::Int,                    // mIsContextual
            FieldOp::Int,                    // mAuthenticationRequired
        ],
        verification: Verification::Full,
    },
    // `PendingIntent.writeToParcel` writes **only** a strong binder
    // (`PendingIntent.java:1500`): the `IIntentSender` the system service
    // returned from `getIntentSender`. It is the codec `Cond[Nested(..)]`
    // needs for the notification's intent fields.
    ParcelableSpec {
        class: "android.app.PendingIntent",
        fields: &[FieldOp::Binder],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.content.pm.PackageManager$UninstallCompleteCallback",
        fields: &[FieldOp::Binder],
        verification: Verification::Full,
    },
    // `AlarmManager$AlarmClockInfo.writeToParcel` (image dex): the trigger time,
    // then `writeParcelable(mShowIntent)` (class name or null, then the
    // `PendingIntent` binder). `setAlarmClock` sends it as `IAlarmManager.set`'s
    // last argument and `getNextAlarmClock` answers with it.
    ParcelableSpec {
        class: "android.app.AlarmManager$AlarmClockInfo",
        fields: &[FieldOp::Long, FieldOp::Named("android.app.PendingIntent")],
        verification: Verification::Full,
    },
    // `Icon.writeToParcel` switches on `mType`, so it has no single field list:
    // the type tag selects the branch. [`read_icon`]/[`write_icon`] cover the
    // resource, URI and data branches; a bitmap icon is a structured
    // `UnsupportedParcelable` (a `Bitmap` payload is not modelled).
    ParcelableSpec {
        class: "android.graphics.drawable.Icon",
        fields: &[],
        verification: Verification::Curated,
    },
    // `PictureInPictureParams.writeToParcel` (API 34): two nullable
    // `Rational` pairs, optional action list, optional close action,
    // source-rect hint, three nullable booleans, title, subtitle and
    // launch-into-PiP flag.
    ParcelableSpec {
        class: "android.app.PictureInPictureParams",
        fields: &[
            FieldOp::Cond(&[FieldOp::Int, FieldOp::Int]),
            FieldOp::Cond(&[FieldOp::Int, FieldOp::Int]),
            FieldOp::Cond(&[FieldOp::TypedList("android.app.RemoteAction")]),
            FieldOp::Typed("android.app.RemoteAction"),
            FieldOp::Cond(&[FieldOp::Nested("android.graphics.Rect")]),
            FieldOp::Cond(&[FieldOp::Bool]),
            FieldOp::Cond(&[FieldOp::Bool]),
            FieldOp::Cond(&[FieldOp::CharSequence]),
            FieldOp::Cond(&[FieldOp::CharSequence]),
            FieldOp::Cond(&[FieldOp::Bool]),
        ],
        verification: Verification::Full,
    },
    // `RemoteAction.writeToParcel` (API 34): icon, title, content
    // description, pending intent, enabled and should-show-icon flags.
    ParcelableSpec {
        class: "android.app.RemoteAction",
        fields: &[
            FieldOp::Icon,
            FieldOp::CharSequence,
            FieldOp::CharSequence,
            FieldOp::Nested("android.app.PendingIntent"),
            FieldOp::Bool,
            FieldOp::Bool,
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.app.PictureInPictureUiState",
        fields: &[FieldOp::Bool],
        verification: Verification::Full,
    },
    ParcelableSpec {
        // `BluetoothDevice.writeToParcel` (image dex `BluetoothDevice.writeToParcel`:
        // `writeString(mAddress)` then `writeInt(mAddressType)`; the image's
        // `BluetoothDevice(Parcel)` reads `readString()` + `readInt()`).
        // `writeString` is the **UTF-16** string (`Parcel.writeString`), not
        // `writeString8`: a `Str8` here made the client read the address as
        // UTF-16 and abandon the whole `Result`, so
        // `BluetoothAdapter.getBondedDevices()` logged a `TimeoutException` and
        // returned null (MODTAIL2 `BONDED null`). The bonded-device list and the
        // `ACTION_FOUND` extra both carry this payload.
        // `real_java_write_to_parcel_matches_the_rust_codec` byte-compares it.
        class: "android.bluetooth.BluetoothDevice",
        fields: &[FieldOp::Str16, FieldOp::Int],
        verification: Verification::Full,
    },
    // `AccessibilityServiceInfo.writeToParcel`, read off the *image's* own
    // framework dex (`.cache/boot/android-34/dex/framework/classes.dex`,
    // method `writeToParcel(Parcel;I)V`): 22 `Parcel.write*` calls, ending with
    // `mMotionEventSources` and `return-void`.
    //
    // The AOSP tag in `.cache/aosp` (`android-14.0.0_r75`,
    // `AccessibilityServiceInfo.java:1392-1393`) writes one more int,
    // `mObservedMotionEventSources`, at the end. The image's framework does not:
    // its `writeToParcel` and its `initFromParcel` both stop after
    // `mMotionEventSources`, so a parcel that carries a 23rd int leaves 4 stray
    // bytes for the reader. The image dex is authoritative for the wire format
    // (ADR-0031), so the spec (and the module's encoder) stop at 22.
    ParcelableSpec {
        class: "android.accessibilityservice.AccessibilityServiceInfo",
        fields: &[
            FieldOp::Int,                                     // eventTypes
            FieldOp::StringArray,                             // packageNames
            FieldOp::Int,                                     // feedbackType
            FieldOp::Long,                                    // notificationTimeout
            FieldOp::Int,                                     // mNonInteractiveUiTimeout
            FieldOp::Int,                                     // mInteractiveUiTimeout
            FieldOp::Int,                                     // flags
            FieldOp::Int,                                     // crashed
            FieldOp::Named("android.content.ComponentName"),  // mComponentName
            FieldOp::Named("android.content.pm.ResolveInfo"), // mResolveInfo
            FieldOp::Str16,                                   // mSettingsActivityName
            FieldOp::Int,                                     // mCapabilities
            FieldOp::Int,                                     // mSummaryResId
            FieldOp::Str16,                                   // mNonLocalizedSummary
            FieldOp::Int,                                     // mDescriptionResId
            FieldOp::Int,                                     // mAnimatedImageRes
            FieldOp::Int,                                     // mHtmlDescriptionRes
            FieldOp::Str16,                                   // mNonLocalizedDescription
            FieldOp::Bool,                                    // mIsAccessibilityTool
            FieldOp::Str16,                                   // mTileServiceName
            FieldOp::Int,                                     // mIntroResId
            FieldOp::Int,                                     // mMotionEventSources
        ],
        verification: Verification::Full,
    },
    // `android.view.accessibility.AccessibilityWindowAttributes.writeToParcel`
    // (API 34), read off the image dex (`classes.dex`, 2 calls): the window
    // title as a `CharSequence` (span marker + nullable string) and the
    // `LocaleList` as a parcelable. The WMS->a11y
    // `IAccessibilityManager.setAccessibilityWindowAttributes` oneway
    // (`raydo-aidl` table code 31) carries this type as its
    // `writeTypedObject` argument.
    ParcelableSpec {
        class: "android.view.accessibility.AccessibilityWindowAttributes",
        fields: &[
            FieldOp::CharSequence,                   // mWindowTitle
            FieldOp::Named("android.os.LocaleList"), // mLocales
        ],
        verification: Verification::Full,
    },
    // `android.app.ActivityManager$PendingIntentInfo.writeToParcel` (image dex
    // `framework/classes.dex`): `writeString(mCreatorPackage)`,
    // `writeInt(mCreatorUid)`, `writeBoolean(mImmutable)`,
    // `writeInt(mIntentSenderType)`. `IActivityManager.getInfoForIntentSender`
    // answers one, and the framework reads it on the `PendingIntent` path
    // (PIFILLIN).
    ParcelableSpec {
        class: "android.app.ActivityManager$PendingIntentInfo",
        fields: &[FieldOp::Str16, FieldOp::Int, FieldOp::Bool, FieldOp::Int],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.os.storage.StorageVolume",
        fields: &[
            FieldOp::Str8,                           // id
            FieldOp::Str8,                           // path
            FieldOp::Str8,                           // internalPath
            FieldOp::Str8,                           // description
            FieldOp::Int,                            // primary
            FieldOp::Int,                            // removable
            FieldOp::Int,                            // emulated
            FieldOp::Int,                            // externallyManaged
            FieldOp::Int,                            // allowMassStorage
            FieldOp::Long,                           // maxFileSize
            FieldOp::Named("android.os.UserHandle"), // owner
            FieldOp::Cond(&[FieldOp::Str8]),         // uuid
            FieldOp::Str8,                           // fsUuid
            FieldOp::Str8,                           // state
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.os.UserHandle",
        fields: &[FieldOp::Int],
        // `UserHandle` has two overloads named `writeToParcel`; the DEX scanner
        // follows the static helper, so this one is curated rather than
        // prefix-verified. The wire form is one int (the user id), confirmed
        // against the image's `UserHandle(Parcel)`.
        verification: Verification::Curated,
    },
    ParcelableSpec {
        class: "android.content.pm.IncrementalStatesInfo",
        fields: &[FieldOp::Bool, FieldOp::Float, FieldOp::Long],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.content.pm.LauncherActivityInfoInternal",
        fields: &[
            FieldOp::Typed("android.content.pm.ActivityInfo"),
            FieldOp::Typed("android.content.pm.IncrementalStatesInfo"),
            FieldOp::Typed("android.os.UserHandle"),
        ],
        verification: Verification::Full,
    },
    // `android.os.WorkSource.writeToParcel` (`WorkSource.java:1165-1179`):
    // `mNum`, `int[] mUids`, `String[] mNames`, then the `mChains` pre-allocation
    // count (`-1` for null) and, when non-null, `writeParcelableList(mChains)`.
    // `WorkSource(Parcel)` (`:125-135`) reads the same shape. microG passes a
    // `WorkSource` extra in the location service start Intent.
    ParcelableSpec {
        class: "android.os.WorkSource",
        fields: &[
            FieldOp::Int,                                                // mNum
            FieldOp::IntArray,                                           // mUids
            FieldOp::StringArray,                                        // mNames
            FieldOp::OptParcelableList("android.os.WorkSource$WorkChain"), // mChains
        ],
        verification: Verification::Full,
    },
    // `android.os.WorkSource$WorkChain.writeToParcel` (`WorkSource.java:1097-1102`):
    // `mSize`, `int[] mUids`, `String[] mTags`.
    ParcelableSpec {
        class: "android.os.WorkSource$WorkChain",
        fields: &[
            FieldOp::Int,         // mSize
            FieldOp::IntArray,    // mUids
            FieldOp::StringArray, // mTags
        ],
        verification: Verification::Full,
    },
    // `android.os.ParcelDuration(Parcel)` (`ParcelDuration.java:60-63`):
    // `mSeconds = readLong()`, then `mNanos = readInt()`; `writeToParcel`
    // writes the same two fields. `IPowerManager` uses it for the battery
    // discharge prediction.
    ParcelableSpec {
        class: "android.os.ParcelDuration",
        fields: &[
            FieldOp::Long, // mSeconds
            FieldOp::Int,  // mNanos
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.media.AudioAttributes",
        fields: &[
            FieldOp::Int,         // content type
            FieldOp::Int,         // flags
            FieldOp::Int,         // usage
            FieldOp::Int,         // capture preset
            FieldOp::Int,         // ? (image classes2.dex)
            FieldOp::StringArray, // tags (image writes StringArray before the string)
            FieldOp::Str16,       // formatted tags (nullable: -1)
            FieldOp::Int,         // bundle presence
            FieldOp::Bundle,
        ],
        verification: Verification::Prefix,
    },
    ParcelableSpec {
        class: "android.media.MediaRoute2Info",
        fields: &[
            FieldOp::Str16,
            FieldOp::CharSequence,
            FieldOp::StringList,
            FieldOp::Int,
            FieldOp::Bool,
            FieldOp::Named("android.net.Uri"),
            FieldOp::CharSequence,
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::Str16,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::StringArray,
            FieldOp::Bundle,
            FieldOp::Str16,
            FieldOp::Bool,
            FieldOp::String8Array,
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.media.RouteDiscoveryPreference",
        fields: &[
            FieldOp::StringList,
            FieldOp::StringList,
            FieldOp::StringList,
            FieldOp::Bool,
            FieldOp::Bundle,
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.media.RoutingSessionInfo",
        fields: &[
            FieldOp::Str16,
            FieldOp::CharSequence,
            FieldOp::Str16,
            FieldOp::Str16,
            FieldOp::Str16,
            FieldOp::StringList,
            FieldOp::StringList,
            FieldOp::StringList,
            FieldOp::StringList,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Bundle,
            FieldOp::Bool,
        ],
        verification: Verification::Full,
    },
    ParcelableSpec {
        class: "android.view.inputmethod.InputMethodSubtype",
        fields: &[
            FieldOp::Int,
            FieldOp::CharSequence,
            FieldOp::Str8,
            FieldOp::Str8,
            FieldOp::Int,
            FieldOp::Str16,
            FieldOp::Str16,
            FieldOp::Str16,
            FieldOp::Str16,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
            FieldOp::Int,
        ],
        verification: Verification::Full,
    },
];

/// Look up a spec by dotted class name.
#[must_use]
pub fn spec_for(class: &str) -> Option<&'static ParcelableSpec> {
    SPECS.iter().find(|s| s.class == class)
}

/// True when a codec exists for `class`.
#[must_use]
pub fn has_codec(class: &str) -> bool {
    spec_for(class).is_some()
}

// ---------------------------------------------------------------------------
// `android.content.AttributionSource` proxy chains (MG4)
// ---------------------------------------------------------------------------

/// One decoded `android.content.AttributionSource` hop used by the AppOps
/// proxy calls. `next` is `Some` only for the proxied hop of a one-hop chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributionSourceData {
    /// `AttributionSourceState.pid`.
    pub pid: i32,
    /// `AttributionSourceState.uid`.
    pub uid: i32,
    /// `AttributionSourceState.packageName`.
    pub package_name: Option<String>,
    /// `AttributionSourceState.attributionTag`.
    pub attribution_tag: Option<String>,
    /// `AttributionSourceState.token`.
    pub token: Option<raydo_parcel::BinderId>,
    /// First `next` hop, or `None` when the chain ends here.
    pub next: Option<Box<AttributionSourceData>>,
}

const ATTRIBUTION_SOURCE_CLASS: &str = "android.content.AttributionSource";
const ATTRIBUTION_SOURCE_STATE_CLASS: &str = "android.content.AttributionSourceState";
const ATTRIBUTION_SOURCE_MAX_HOPS: usize = 2;

/// Decode one `AttributionSource` value and reject malformed fields or chains
/// longer than two hops before the AppOps service applies caller and grant
/// checks. A missing `next` hop is returned as `next: None`; the proxy calls
/// reject it as an unsupported chain.
pub fn attribution_source_data(
    value: &Value,
) -> std::result::Result<AttributionSourceData, String> {
    let parcelable = match value {
        Value::TypedObject(p) | Value::Parcelable(p) | Value::NamedParcelable(p) => p,
        other => return Err(format!("expected AttributionSource typed object, got {other:?}")),
    };
    parse_attribution_source(parcelable, ATTRIBUTION_SOURCE_CLASS, 1)
}

/// Decode an `android.content.AttributionSourceState` typed object argument.
pub fn attribution_source_state_data(
    value: &Value,
) -> std::result::Result<AttributionSourceData, String> {
    let parcelable = match value {
        Value::TypedObject(p) | Value::Parcelable(p) | Value::NamedParcelable(p) => p,
        other => {
            return Err(format!(
                "expected AttributionSourceState typed object, got {other:?}"
            ))
        }
    };
    parse_attribution_source(parcelable, ATTRIBUTION_SOURCE_STATE_CLASS, 1)
}

/// Decode the `AttributionSourceState` at the read position of a raw transaction.
pub(crate) fn read_attribution_source_state(parcel: &mut Parcel) -> Result<AttributionSourceData> {
    if !parcel.read_parcelable_marker()? {
        return Err(bad("AttributionSourceState is null"));
    }
    let source = read_payload(ATTRIBUTION_SOURCE_STATE_CLASS, parcel)?;
    parse_attribution_source(&source, ATTRIBUTION_SOURCE_STATE_CLASS, 1).map_err(bad)
}

fn parse_attribution_source(
    parcelable: &Parcelable,
    expected_class: &str,
    hop: usize,
) -> std::result::Result<AttributionSourceData, String> {
    if hop > ATTRIBUTION_SOURCE_MAX_HOPS {
        return Err(format!(
            "unsupported attribution chain: more than {ATTRIBUTION_SOURCE_MAX_HOPS} hops"
        ));
    }
    let Parcelable::Ordered { class, values } = parcelable else {
        return Err("unsupported attribution source: null or non-ordered payload".to_string());
    };
    if class != expected_class {
        return Err(format!("expected {expected_class}, got {class}"));
    }
    if values.len() != 8 {
        return Err(format!(
            "{expected_class} has {} fields, expected 8",
            values.len()
        ));
    }
    let int_field = |index: usize, name: &str| -> std::result::Result<i32, String> {
        match &values[index] {
            Value::Int(v) => Ok(*v),
            other => Err(format!("{expected_class}.{name} is not int: {other:?}")),
        }
    };
    let str_field = |index: usize, name: &str| -> std::result::Result<Option<String>, String> {
        match &values[index] {
            Value::Str(v) | Value::Str8(v) => Ok(v.clone()),
            other => Err(format!("{expected_class}.{name} is not string: {other:?}")),
        }
    };
    let _size = int_field(0, "size")?;
    let pid = int_field(1, "pid")?;
    let uid = int_field(2, "uid")?;
    let package_name = str_field(3, "packageName")?;
    let attribution_tag = str_field(4, "attributionTag")?;
    let token = match &values[5] {
        Value::Binder(token) => *token,
        other => return Err(format!("{expected_class}.token is not binder: {other:?}")),
    };
    match &values[6] {
        Value::StringArray(_) => {}
        other => {
            return Err(format!(
                "{expected_class}.renouncedPermissions is not StringArray: {other:?}"
            ))
        }
    }
    let next = match &values[7] {
        Value::List(None) => None,
        Value::List(Some(items)) if items.is_empty() => None,
        Value::List(Some(items)) if items.len() == 1 => {
            let nested = match &items[0] {
                Value::Parcelable(p) | Value::TypedObject(p) | Value::NamedParcelable(p) => p,
                other => {
                    return Err(format!(
                        "unsupported attribution chain: next element is not a parcelable ({other:?})"
                    ))
                }
            };
            let data = parse_attribution_source(
                nested,
                ATTRIBUTION_SOURCE_STATE_CLASS,
                hop + 1,
            )?;
            Some(Box::new(data))
        }
        Value::List(Some(items)) => {
            return Err(format!(
                "unsupported attribution chain: {} next hops",
                items.len()
            ));
        }
        other => return Err(format!("{expected_class}.next is not a typed array: {other:?}")),
    };
    Ok(AttributionSourceData {
        pid,
        uid,
        package_name,
        attribution_tag,
        token,
        next,
    })
}

// ---------------------------------------------------------------------------
// `android.app.SyncNotedAppOp` (MG3 direct AppOps notes and starts)
// ---------------------------------------------------------------------------

/// `android.app.SyncNotedAppOp`: the reply of `IAppOpsService.noteOperation` /
/// `startOperation`. Its `DataClass` payload is one flag byte, mode, op code
/// and the two optional String16 fields the flag byte gates.
pub const SYNC_NOTED_APP_OP_CLASS: &str = "android.app.SyncNotedAppOp";
/// `SyncNotedAppOp.writeToParcel`: `mAttributionTag != null`.
pub const SYNC_NOTED_APP_OP_TAG_FLAG: u8 = 0x04;
/// `SyncNotedAppOp.writeToParcel`: `mPackageName != null`.
pub const SYNC_NOTED_APP_OP_PACKAGE_FLAG: u8 = 0x08;
const SYNC_NOTED_APP_OP_FLAGS: u8 = SYNC_NOTED_APP_OP_TAG_FLAG | SYNC_NOTED_APP_OP_PACKAGE_FLAG;
/// `AppOpsManager._NUM_OP` in API 34: `SyncNotedAppOp` validates this range.
const SYNC_NOTED_APP_OP_CODES: i32 = 148;

/// Build the `android.app.SyncNotedAppOp` parcelable reply for the direct
/// `IAppOpsService` note/start calls.
#[must_use]
pub fn sync_noted_app_op(
    mode: i32,
    code: i32,
    attribution_tag: Option<&str>,
    package_name: Option<&str>,
) -> Parcelable {
    let mut flags = 0u8;
    if attribution_tag.is_some() {
        flags |= SYNC_NOTED_APP_OP_TAG_FLAG;
    }
    if package_name.is_some() {
        flags |= SYNC_NOTED_APP_OP_PACKAGE_FLAG;
    }
    Parcelable::ordered(
        SYNC_NOTED_APP_OP_CLASS,
        vec![
            Value::Byte(flags as i8),
            Value::Int(mode),
            Value::Int(code),
            Value::Str(attribution_tag.map(str::to_string)),
            Value::Str(package_name.map(str::to_string)),
        ],
    )
}

fn read_sync_noted_app_op(parcel: &mut Parcel) -> Result<Parcelable> {
    let flags = parcel.read_byte()? as u8;
    if flags & !SYNC_NOTED_APP_OP_FLAGS != 0 {
        return Err(bad(format!(
            "SyncNotedAppOp has unknown flag bits 0x{flags:02x}"
        )));
    }
    let mode = parcel.read_int32()?;
    let code = parcel.read_int32()?;
    if !(0..SYNC_NOTED_APP_OP_CODES).contains(&code) {
        return Err(bad(format!("SyncNotedAppOp op code {code} is outside 0..147")));
    }
    let attribution_tag = if flags & SYNC_NOTED_APP_OP_TAG_FLAG != 0 {
        Some(
            parcel
                .read_string16()?
                .ok_or_else(|| bad("SyncNotedAppOp tag flag set but string is null"))?,
        )
    } else {
        None
    };
    let package_name = if flags & SYNC_NOTED_APP_OP_PACKAGE_FLAG != 0 {
        Some(
            parcel
                .read_string16()?
                .ok_or_else(|| bad("SyncNotedAppOp package flag set but string is null"))?,
        )
    } else {
        None
    };
    Ok(Parcelable::ordered(
        SYNC_NOTED_APP_OP_CLASS,
        vec![
            Value::Byte(flags as i8),
            Value::Int(mode),
            Value::Int(code),
            Value::Str(attribution_tag),
            Value::Str(package_name),
        ],
    ))
}

fn write_sync_noted_app_op(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    let Parcelable::Ordered { class, values } = value else {
        return Err(bad("SyncNotedAppOp payload is not an ordered parcelable"));
    };
    if class != SYNC_NOTED_APP_OP_CLASS || values.len() != 5 {
        return Err(bad(format!(
            "expected {SYNC_NOTED_APP_OP_CLASS} with 5 fields, got {class} with {}",
            values.len()
        )));
    }
    let flags = expect_byte(&values[0])? as u8;
    if flags & !SYNC_NOTED_APP_OP_FLAGS != 0 {
        return Err(bad(format!(
            "SyncNotedAppOp has unknown flag bits 0x{flags:02x}"
        )));
    }
    let mode = expect_int(&values[1])?;
    let code = expect_int(&values[2])?;
    if !(0..SYNC_NOTED_APP_OP_CODES).contains(&code) {
        return Err(bad(format!("SyncNotedAppOp op code {code} is outside 0..147")));
    }
    let attribution_tag = expect_str(&values[3])?;
    let package_name = expect_str(&values[4])?;
    if (flags & SYNC_NOTED_APP_OP_TAG_FLAG != 0) != attribution_tag.is_some()
        || (flags & SYNC_NOTED_APP_OP_PACKAGE_FLAG != 0) != package_name.is_some()
    {
        return Err(bad("SyncNotedAppOp flags do not match string presence"));
    }
    parcel.write_byte(flags as i8);
    parcel.write_int32(mode);
    parcel.write_int32(code);
    if let Some(tag) = attribution_tag {
        parcel.write_string16(tag)?;
    }
    if let Some(package) = package_name {
        parcel.write_string16(package)?;
    }
    Ok(())
}

/// `android.app.AppOpsManager$PackageOps`: the reply of AppOps query methods.
pub const PACKAGE_OPS_CLASS: &str = "android.app.AppOpsManager$PackageOps";
/// `android.app.AppOpsManager$OpEntry`: one operation row in a `PackageOps`.
pub const OP_ENTRY_CLASS: &str = "android.app.AppOpsManager$OpEntry";

/// Build a `PackageOps` parcelable with mode-only `OpEntry` rows.
#[must_use]
pub fn app_ops_package_ops(
    package_name: Option<&str>,
    uid: i32,
    entries: &[(i32, i32)],
) -> Parcelable {
    let entries = entries
        .iter()
        .map(|(op, mode)| {
            Value::Parcelable(Parcelable::ordered(
                OP_ENTRY_CLASS,
                vec![
                    Value::Int(*op),
                    Value::Int(*mode),
                    Value::Map(Some(Vec::new())),
                ],
            ))
        })
        .collect();
    Parcelable::ordered(
        PACKAGE_OPS_CLASS,
        vec![
            Value::Str(package_name.map(str::to_string)),
            Value::Int(uid),
            Value::List(Some(entries)),
        ],
    )
}

fn read_app_ops_package_ops(parcel: &mut Parcel) -> Result<Parcelable> {
    let package_name = parcel.read_string16()?;
    let uid = parcel.read_int32()?;
    let count = parcel.read_int32()?;
    if count < 0 {
        return Err(bad(format!("PackageOps has negative op count {count}")));
    }
    let mut entries = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let op = parcel.read_int32()?;
        let mode = parcel.read_int32()?;
        let map_count = parcel.read_int32()?;
        if map_count != 0 {
            return Err(bad(format!(
                "PackageOps attributed op entries are not supported (map count {map_count})"
            )));
        }
        entries.push(Value::Parcelable(Parcelable::ordered(
            OP_ENTRY_CLASS,
            vec![
                Value::Int(op),
                Value::Int(mode),
                Value::Map(Some(Vec::new())),
            ],
        )));
    }
    Ok(Parcelable::ordered(
        PACKAGE_OPS_CLASS,
        vec![
            Value::Str(package_name),
            Value::Int(uid),
            Value::List(Some(entries)),
        ],
    ))
}

fn write_app_ops_package_ops(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    let Parcelable::Ordered { class, values } = value else {
        return Err(bad("PackageOps payload is not an ordered parcelable"));
    };
    if class != PACKAGE_OPS_CLASS || values.len() != 3 {
        return Err(bad(format!(
            "expected {PACKAGE_OPS_CLASS} with 3 fields, got {class} with {}",
            values.len()
        )));
    }
    let package_name = expect_str(&values[0])?;
    let uid = expect_int(&values[1])?;
    let Value::List(Some(entries)) = &values[2] else {
        return Err(bad("PackageOps entries must be a list"));
    };
    parcel.write_string16_opt(package_name)?;
    parcel.write_int32(uid);
    parcel.write_int32(
        i32::try_from(entries.len()).map_err(|_| bad("PackageOps has too many ops"))?,
    );
    for entry in entries {
        let Some(Parcelable::Ordered { class, values }) = entry.as_parcelable() else {
            return Err(bad("PackageOps entry is not an ordered parcelable"));
        };
        if class != OP_ENTRY_CLASS || values.len() != 3 {
            return Err(bad(format!(
                "expected {OP_ENTRY_CLASS} with 3 fields, got {class} with {}",
                values.len()
            )));
        }
        let op = expect_int(&values[0])?;
        let mode = expect_int(&values[1])?;
        if !matches!(&values[2], Value::Map(Some(entries)) if entries.is_empty()) {
            return Err(bad("PackageOps attributed op entries are not supported"));
        }
        parcel.write_int32(op);
        parcel.write_int32(mode);
        parcel.write_int32(0);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// `android.media.AudioAttributes` (MODNOTIF3 transcription, corrected)
// ---------------------------------------------------------------------------

/// `android.media.AudioAttributes` — `writeToParcel` switches on the parcel
/// flags (`FLATTEN_TAGS`), so it is a curated codec like [`read_icon`].
pub const AUDIO_ATTRIBUTES_CLASS: &str = "android.media.AudioAttributes";
/// `android.media.AudioRecordingConfiguration` — `writeToParcel` in
/// `base/media/java/android/media/AudioRecordingConfiguration.java:351`.
pub const AUDIO_RECORDING_CONFIGURATION_CLASS: &str =
    "android.media.AudioRecordingConfiguration";
/// `AudioAttributes.FLATTEN_TAGS` (`base/media/java/android/media/AudioAttributes.java:1339`).
const AUDIO_ATTR_FLATTEN_TAGS: i32 = 0x1;
/// `AudioAttributes.ATTR_PARCEL_IS_NULL_BUNDLE` (`:1341`) — no bundle body follows.
const AUDIO_ATTR_NULL_BUNDLE: i32 = -1977;
/// `AudioAttributes.ATTR_PARCEL_IS_VALID_BUNDLE` (`:1342`).
const AUDIO_ATTR_VALID_BUNDLE: i32 = 1980;

/// `android.media.AudioPlaybackConfiguration` (`AudioPlaybackConfiguration.java:777-795`).
pub const AUDIO_PLAYBACK_CONFIGURATION_CLASS: &str = "android.media.AudioPlaybackConfiguration";

/// `AudioAttributes.writeToParcel` (`AudioAttributes.java:1349-1368`).
///
/// The MODNOTIF3 transcription assumed a fixed `StringArray` + `String` + bundle
/// pair; the real writer emits **one** of the tag forms (chosen by
/// `FLATTEN_TAGS`) and the bundle only after a `VALID_BUNDLE` sentinel. A real
/// `Notification.Builder` notification (MODNOTIF5's ART run) carries the
/// non-flattened form with a null bundle, which the fixed list over-read by 8
/// bytes and desynchronised every field after it.
fn read_audio_attributes(parcel: &mut Parcel) -> Result<Parcelable> {
    let usage = parcel.read_int32()?;
    let content_type = parcel.read_int32()?;
    let source = parcel.read_int32()?;
    let flags = parcel.read_int32()?;
    let parcel_flags = parcel.read_int32()?;
    let tags = if parcel_flags & AUDIO_ATTR_FLATTEN_TAGS != 0 {
        Value::Str(parcel.read_string16()?)
    } else {
        Value::StringArray(parcel.read_string16_array()?)
    };
    let mut values = vec![
        Value::Int(usage),
        Value::Int(content_type),
        Value::Int(source),
        Value::Int(flags),
        Value::Int(parcel_flags),
        tags,
    ];
    match parcel.read_int32()? {
        AUDIO_ATTR_NULL_BUNDLE => {
            values.push(Value::Cond {
                present: false,
                values: Vec::new(),
            });
        }
        AUDIO_ATTR_VALID_BUNDLE => {
            values.push(Value::Cond {
                present: true,
                values: vec![Value::Bundle(read_bundle(parcel)?)],
            });
        }
        other => {
            return Err(bad(format!(
                "AudioAttributes bundle marker {other} (expected {AUDIO_ATTR_NULL_BUNDLE} or {AUDIO_ATTR_VALID_BUNDLE})"
            )))
        }
    }
    Ok(Parcelable::ordered(AUDIO_ATTRIBUTES_CLASS, values))
}

/// The writer for [`AUDIO_RECORDING_CONFIGURATION_CLASS`]'s 12-field value
/// shape. The two `AudioFormat` fields are 5-int arrays and the two effect
/// lists are empty (this Session has no audio effects on an input).
fn write_audio_recording_configuration(parcel: &mut Parcel, values: &[Value]) -> Result<()> {
    if values.len() != 12 {
        return Err(ServiceError::BadReply {
            interface: "parcelable".into(),
            method: AUDIO_RECORDING_CONFIGURATION_CLASS.into(),
            detail: format!("expected 12 fields, got {}", values.len()),
        });
    }
    parcel.write_int32(expect_int(&values[0])?);
    parcel.write_int32(expect_int(&values[1])?);
    for value in &values[2..4] {
        let format = expect_int_array(value)?
            .ok_or_else(|| bad("AudioRecordingConfiguration format is null"))?;
        if format.len() != 5 {
            return Err(bad(format!(
                "AudioRecordingConfiguration format has {} fields, expected 5",
                format.len()
            )));
        }
        for field in format {
            parcel.write_int32(*field);
        }
    }
    parcel.write_int32(expect_int(&values[4])?);
    parcel.write_string16_opt(expect_str(&values[5])?)?;
    parcel.write_int32(expect_int(&values[6])?);
    parcel.write_int32(expect_int(&values[7])?);
    parcel.write_bool(expect_bool(&values[8])?);
    parcel.write_int32(expect_int(&values[9])?);
    let client_effects = expect_int(&values[10])?;
    let device_effects = expect_int(&values[11])?;
    if client_effects != 0 || device_effects != 0 {
        return Err(unsupported("android.media.audiofx.AudioEffect.Descriptor"));
    }
    parcel.write_int32(0);
    parcel.write_int32(0);
    Ok(())
}

fn read_audio_recording_configuration(parcel: &mut Parcel) -> Result<Parcelable> {
    let session_id = parcel.read_int32()?;
    let source = parcel.read_int32()?;
    let mut format = || -> Result<Value> {
        let mut fields = Vec::with_capacity(5);
        for _ in 0..5 {
            fields.push(parcel.read_int32()?);
        }
        Ok(Value::IntArray(Some(fields)))
    };
    let client_format = format()?;
    let device_format = format()?;
    let client_session = parcel.read_int32()?;
    let package = parcel.read_string16()?;
    let client_uid = parcel.read_int32()?;
    let port_id = parcel.read_int32()?;
    let silenced = parcel.read_bool()?;
    let client_source = parcel.read_int32()?;
    let client_effects = parcel.read_int32()?;
    let device_effects = parcel.read_int32()?;
    if client_effects != 0 || device_effects != 0 {
        return Err(unsupported("android.media.audiofx.AudioEffect.Descriptor"));
    }
    Ok(Parcelable::ordered(
        AUDIO_RECORDING_CONFIGURATION_CLASS,
        vec![
            Value::Int(session_id),
            Value::Int(source),
            client_format,
            device_format,
            Value::Int(client_session),
            Value::Str(package),
            Value::Int(client_uid),
            Value::Int(port_id),
            Value::Bool(silenced),
            Value::Int(client_source),
            Value::Int(0),
            Value::Int(0),
        ],
    ))
}

/// The writer for [`read_audio_attributes`]'s value shape.
fn write_audio_attributes(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    let Parcelable::Ordered { class, values } = value else {
        return Err(bad("AudioAttributes payload is not an ordered parcelable"));
    };
    if class != AUDIO_ATTRIBUTES_CLASS || values.len() != 7 {
        return Err(bad(format!(
            "expected {AUDIO_ATTRIBUTES_CLASS} with 7 fields, got {class} with {}",
            values.len()
        )));
    }
    parcel.write_int32(expect_int(&values[0])?); // usage
    parcel.write_int32(expect_int(&values[1])?); // contentType
    parcel.write_int32(expect_int(&values[2])?); // source
    parcel.write_int32(expect_int(&values[3])?); // flags
    let parcel_flags = expect_int(&values[4])?;
    parcel.write_int32(parcel_flags);
    if parcel_flags & AUDIO_ATTR_FLATTEN_TAGS != 0 {
        parcel.write_string16_opt(expect_str(&values[5])?)?;
    } else {
        let tags = expect_string_array(&values[5])?;
        let tags: Option<Vec<&str>> = tags.map(|items| {
            items
                .iter()
                .map(|item| item.as_deref().unwrap_or_default())
                .collect()
        });
        parcel.write_string16_array(tags.as_deref())?;
    }
    match &values[6] {
        Value::Cond { present: false, .. } => {
            parcel.write_int32(AUDIO_ATTR_NULL_BUNDLE);
            Ok(())
        }
        Value::Cond {
            present: true,
            values,
        } => {
            parcel.write_int32(AUDIO_ATTR_VALID_BUNDLE);
            let Value::Bundle(bundle) = values
                .first()
                .ok_or_else(|| bad("AudioAttributes bundle"))?
            else {
                return Err(bad("AudioAttributes bundle field is not a Bundle"));
            };
            write_bundle(parcel, bundle.as_ref())
        }
        _ => Err(bad("AudioAttributes bundle field is not Cond")),
    }
}

fn read_audio_playback_configuration(parcel: &mut Parcel) -> Result<Parcelable> {
    let mut values = Vec::with_capacity(13);
    for _ in 0..7 {
        values.push(Value::Int(parcel.read_int32()?));
    }
    values.push(Value::Parcelable(read_audio_attributes(parcel)?));
    values.push(Value::Binder(parcel.read_strong_binder()?));
    values.push(Value::Int(parcel.read_int32()?));
    values.push(Value::Bool(parcel.read_bool()?));
    values.push(Value::Int(parcel.read_int32()?));
    values.push(Value::Int(parcel.read_int32()?));
    Ok(Parcelable::ordered(AUDIO_PLAYBACK_CONFIGURATION_CLASS, values))
}

fn write_audio_playback_configuration(parcel: &mut Parcel, values: &[Value]) -> Result<()> {
    if values.len() != 13 {
        return Err(bad(format!(
            "expected {AUDIO_PLAYBACK_CONFIGURATION_CLASS} with 13 fields, got {}",
            values.len()
        )));
    }
    for value in &values[..7] {
        parcel.write_int32(expect_int(value)?);
    }
    let attributes = expect_parcelable(&values[7])?;
    write_audio_attributes(parcel, attributes)?;
    parcel.write_strong_binder_opt(values[8].as_binder());
    parcel.write_int32(expect_int(&values[9])?);
    parcel.write_bool(expect_bool(&values[10])?);
    parcel.write_int32(expect_int(&values[11])?);
    parcel.write_int32(expect_int(&values[12])?);
    Ok(())
}


pub const AUDIO_FORMAT_CLASS: &str = "android.media.AudioFormat";
pub const AUDIO_MIX_MATCH_CRITERION_CLASS: &str =
    "android.media.audiopolicy.AudioMixingRule$AudioMixMatchCriterion";
pub const AUDIO_MIXING_RULE_CLASS: &str = "android.media.audiopolicy.AudioMixingRule";
pub const AUDIO_MIX_CLASS: &str = "android.media.audiopolicy.AudioMix";
pub const AUDIO_POLICY_CONFIG_CLASS: &str = "android.media.audiopolicy.AudioPolicyConfig";

const AUDIO_FORMAT_PROPERTY_ENCODING: i32 = 1 << 0;
const AUDIO_FORMAT_PROPERTY_SAMPLE_RATE: i32 = 1 << 1;
const AUDIO_FORMAT_PROPERTY_CHANNEL_MASK: i32 = 1 << 2;
const AUDIO_FORMAT_PROPERTY_CHANNEL_INDEX_MASK: i32 = 1 << 3;
const AUDIO_FORMAT_CHANNEL_IN_MONO: i32 = 0x10;
const AUDIO_FORMAT_CHANNEL_OUT_MONO: i32 = 0x4;
const AUDIO_FORMAT_ENCODING_DEFAULT: i32 = 1;
const AUDIO_FORMAT_ENCODING_PCM_16BIT: i32 = 2;
const AUDIO_FORMAT_ENCODING_PCM_8BIT: i32 = 3;
const AUDIO_FORMAT_ENCODING_PCM_FLOAT: i32 = 4;
const AUDIO_FORMAT_ENCODING_PCM_24BIT_PACKED: i32 = 21;
const AUDIO_FORMAT_ENCODING_PCM_32BIT: i32 = 22;
const AUDIO_FORMAT_PCM_FLOAT_BYTES: i32 = 4;
const AUDIO_FORMAT_PCM_24_BYTES: i32 = 3;

const AUDIO_MIX_RULE_EXCLUSION_MASK: i32 = 0x8000;
const AUDIO_MIX_RULE_MATCH_ATTRIBUTE_USAGE: i32 = 1;
const AUDIO_MIX_RULE_MATCH_ATTRIBUTE_CAPTURE_PRESET: i32 = 2;
const AUDIO_MIX_RULE_MATCH_UID: i32 = 4;
const AUDIO_MIX_RULE_MATCH_USERID: i32 = 8;
const AUDIO_MIX_RULE_MATCH_AUDIO_SESSION_ID: i32 = 16;
const AUDIO_MIX_RULE_MAX_CRITERIA: i32 = 1024;

const AUDIO_MIX_ROUTE_FLAG_RENDER: i32 = 1;
const AUDIO_MIX_ROUTE_FLAG_LOOP_BACK: i32 = 2;
const AUDIO_MIX_ROUTE_FLAG_SUPPORTED: i32 =
    AUDIO_MIX_ROUTE_FLAG_RENDER | AUDIO_MIX_ROUTE_FLAG_LOOP_BACK;
const AUDIO_MIX_CALLBACK_FLAG_NOTIFY_ACTIVITY: i32 = 1;
const AUDIO_MIX_TYPE_PLAYERS: i32 = 0;
const AUDIO_MIX_TYPE_RECORDERS: i32 = 1;
const AUDIO_DEVICE_NONE: i32 = 0;
const AUDIO_DEVICE_OUT_REMOTE_SUBMIX: i32 = 0x8000;
const AUDIO_DEVICE_IN_REMOTE_SUBMIX: i32 = 0x8000_0100u32 as i32;
const AUDIO_DEVICE_BIT_IN: u32 = 0x8000_0000;

const AUDIO_POLICY_CONFIG_MAX_MIXES: i32 = 1024;

fn read_audio_format(parcel: &mut Parcel) -> Result<Parcelable> {
    let property_mask = parcel.read_int32()?;
    let mut encoding = parcel.read_int32()?;
    let mut sample_rate = parcel.read_int32()?;
    let mut channel_mask = parcel.read_int32()?;
    let mut channel_index_mask = parcel.read_int32()?;
    if property_mask & AUDIO_FORMAT_PROPERTY_ENCODING == 0 {
        encoding = 0;
    }
    if property_mask & AUDIO_FORMAT_PROPERTY_SAMPLE_RATE == 0 {
        sample_rate = 0;
    }
    if property_mask & AUDIO_FORMAT_PROPERTY_CHANNEL_MASK == 0 {
        channel_mask = 0;
    }
    if property_mask & AUDIO_FORMAT_PROPERTY_CHANNEL_INDEX_MASK == 0 {
        channel_index_mask = 0;
    }
    Ok(Parcelable::ordered(
        AUDIO_FORMAT_CLASS,
        vec![
            Value::Int(property_mask),
            Value::Int(encoding),
            Value::Int(sample_rate),
            Value::Int(channel_mask),
            Value::Int(channel_index_mask),
        ],
    ))
}

fn write_audio_format(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    let Parcelable::Ordered { class, values } = value else {
        return Err(bad("AudioFormat payload is not an ordered parcelable"));
    };
    if class != AUDIO_FORMAT_CLASS || values.len() != 5 {
        return Err(bad(format!(
            "expected {AUDIO_FORMAT_CLASS} with 5 fields, got {class} with {}",
            values.len()
        )));
    }
    for value in values {
        parcel.write_int32(expect_int(value)?);
    }
    Ok(())
}

fn audio_format_field(format: &Parcelable, index: usize) -> Result<i32> {
    let Parcelable::Ordered { class, values } = format else {
        return Err(bad("AudioFormat payload is not an ordered parcelable"));
    };
    if class != AUDIO_FORMAT_CLASS || values.len() != 5 {
        return Err(bad(format!(
            "expected {AUDIO_FORMAT_CLASS} with 5 fields, got {class} with {}",
            values.len()
        )));
    }
    expect_int(&values[index])
}

fn audio_format_channel_count(format: &Parcelable) -> Result<i32> {
    let channel_mask = audio_format_field(format, 3)? as u32;
    let index_mask = audio_format_field(format, 4)? as u32;
    let index_count = index_mask.count_ones() as i32;
    let mask_count = channel_mask.count_ones() as i32;
    if mask_count == 0 {
        Ok(index_count)
    } else if mask_count != index_count && index_count != 0 {
        Ok(0)
    } else {
        Ok(mask_count)
    }
}

fn audio_format_bytes_per_sample(encoding: i32) -> Result<i32> {
    match encoding {
        AUDIO_FORMAT_ENCODING_PCM_8BIT => Ok(1),
        AUDIO_FORMAT_ENCODING_PCM_16BIT
        | AUDIO_FORMAT_ENCODING_DEFAULT => Ok(2),
        AUDIO_FORMAT_ENCODING_PCM_24BIT_PACKED => Ok(AUDIO_FORMAT_PCM_24_BYTES),
        AUDIO_FORMAT_ENCODING_PCM_FLOAT | AUDIO_FORMAT_ENCODING_PCM_32BIT => {
            Ok(AUDIO_FORMAT_PCM_FLOAT_BYTES)
        }
        _ => Err(bad(format!("Bad audio format {encoding}"))),
    }
}

fn normalize_audio_mix_format(format: &Parcelable) -> Result<Parcelable> {
    let Parcelable::Ordered { class, values } = format else {
        return Err(bad("AudioFormat payload is not an ordered parcelable"));
    };
    if class != AUDIO_FORMAT_CLASS || values.len() != 5 {
        return Err(bad(format!(
            "expected {AUDIO_FORMAT_CLASS} with 5 fields, got {class} with {}",
            values.len()
        )));
    }
    let property_mask = expect_int(&values[0])?;
    let channel_mask = expect_int(&values[3])?;
    let mut out = values.clone();
    if property_mask & AUDIO_FORMAT_PROPERTY_CHANNEL_MASK != 0 {
        let channel_count = audio_format_channel_count(format)?;
        if channel_count == 1 && channel_mask == AUDIO_FORMAT_CHANNEL_IN_MONO {
            out[3] = Value::Int(AUDIO_FORMAT_CHANNEL_OUT_MONO);
        }
    }
    Ok(Parcelable::ordered(AUDIO_FORMAT_CLASS, out))
}

fn validate_privileged_capture_format(format: &Parcelable) -> Result<()> {
    let sample_rate = audio_format_field(format, 2)?;
    if !(1..=16_000).contains(&sample_rate) {
        return Err(bad(format!(
            "Privileged audio capture sample rate {sample_rate} can not be over 16kHz"
        )));
    }
    let channel_count = audio_format_channel_count(format)?;
    if !(1..=1).contains(&channel_count) {
        return Err(bad(format!(
            "Privileged audio capture channel count {channel_count} can not be over 1"
        )));
    }
    let encoding = audio_format_field(format, 1)?;
    let linear = matches!(
        encoding,
        AUDIO_FORMAT_ENCODING_PCM_16BIT
            | AUDIO_FORMAT_ENCODING_PCM_8BIT
            | AUDIO_FORMAT_ENCODING_PCM_FLOAT
            | AUDIO_FORMAT_ENCODING_PCM_24BIT_PACKED
            | AUDIO_FORMAT_ENCODING_PCM_32BIT
    );
    if !linear {
        return Err(bad(format!(
            "Privileged audio capture encoding {encoding} is not linear"
        )));
    }
    if audio_format_bytes_per_sample(encoding)? > 2 {
        return Err(bad(format!(
            "Privileged audio capture encoding {encoding} can not be over 2 bytes per sample"
        )));
    }
    Ok(())
}

fn read_audio_mix_match_criterion(parcel: &mut Parcel) -> Result<Parcelable> {
    let rule = parcel.read_int32()?;
    let base = rule & !AUDIO_MIX_RULE_EXCLUSION_MASK;
    let payload = match base {
        AUDIO_MIX_RULE_MATCH_ATTRIBUTE_USAGE | AUDIO_MIX_RULE_MATCH_ATTRIBUTE_CAPTURE_PRESET => {
            Value::Parcelable(read_audio_attributes(parcel)?)
        }
        AUDIO_MIX_RULE_MATCH_UID
        | AUDIO_MIX_RULE_MATCH_USERID
        | AUDIO_MIX_RULE_MATCH_AUDIO_SESSION_ID => Value::Int(parcel.read_int32()?),
        _ => {
            let _ = parcel.read_int32()?;
            return Err(bad(format!("Illegal rule value {rule} in parcel")));
        }
    };
    Ok(Parcelable::ordered(
        AUDIO_MIX_MATCH_CRITERION_CLASS,
        vec![Value::Int(rule), payload],
    ))
}

fn write_audio_mix_match_criterion(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    let Parcelable::Ordered { class, values } = value else {
        return Err(bad(
            "AudioMixMatchCriterion payload is not an ordered parcelable",
        ));
    };
    if class != AUDIO_MIX_MATCH_CRITERION_CLASS || values.len() != 2 {
        return Err(bad(format!(
            "expected {AUDIO_MIX_MATCH_CRITERION_CLASS} with 2 fields, got {class} with {}",
            values.len()
        )));
    }
    let rule = expect_int(&values[0])?;
    parcel.write_int32(rule);
    match rule & !AUDIO_MIX_RULE_EXCLUSION_MASK {
        AUDIO_MIX_RULE_MATCH_ATTRIBUTE_USAGE | AUDIO_MIX_RULE_MATCH_ATTRIBUTE_CAPTURE_PRESET => {
            write_audio_attributes(parcel, expect_parcelable(&values[1])?)
        }
        AUDIO_MIX_RULE_MATCH_UID
        | AUDIO_MIX_RULE_MATCH_USERID
        | AUDIO_MIX_RULE_MATCH_AUDIO_SESSION_ID => {
            parcel.write_int32(expect_int(&values[1])?);
            Ok(())
        }
        _ => Err(bad(format!("Unknown match rule {rule} when writing to Parcel"))),
    }
}

fn criterion_rule(criterion: &Parcelable) -> Result<i32> {
    let Parcelable::Ordered { class, values } = criterion else {
        return Err(bad(
            "AudioMixMatchCriterion payload is not an ordered parcelable",
        ));
    };
    if class != AUDIO_MIX_MATCH_CRITERION_CLASS || values.len() != 2 {
        return Err(bad(format!(
            "expected {AUDIO_MIX_MATCH_CRITERION_CLASS} with 2 fields, got {class} with {}",
            values.len()
        )));
    }
    expect_int(&values[0])
}

fn is_player_mix_rule(base: i32) -> bool {
    matches!(
        base,
        AUDIO_MIX_RULE_MATCH_ATTRIBUTE_USAGE | AUDIO_MIX_RULE_MATCH_USERID
    )
}

fn is_recorder_mix_rule(base: i32) -> bool {
    base == AUDIO_MIX_RULE_MATCH_ATTRIBUTE_CAPTURE_PRESET
}

fn read_audio_mixing_rule(parcel: &mut Parcel) -> Result<Parcelable> {
    let allow_privileged = parcel.read_bool()?;
    let voice_allowed = parcel.read_bool()?;
    let target = parcel.read_int32()?;
    if target != AUDIO_MIX_TYPE_PLAYERS && target != AUDIO_MIX_TYPE_RECORDERS {
        return Err(bad("Illegal argument for mix role"));
    }
    let count = parcel.read_int32()?;
    if !(0..=AUDIO_MIX_RULE_MAX_CRITERIA).contains(&count) {
        return Err(bad(format!(
            "AudioMixingRule has invalid criteria count {count}"
        )));
    }
    let mut values = vec![
        Value::Bool(allow_privileged),
        Value::Bool(voice_allowed),
        Value::Int(target),
        Value::Int(count),
    ];
    let mut rules = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let criterion = read_audio_mix_match_criterion(parcel)?;
        let rule = criterion_rule(&criterion)?;
        let base = rule & !AUDIO_MIX_RULE_EXCLUSION_MASK;
        if (is_player_mix_rule(base) && target != AUDIO_MIX_TYPE_PLAYERS)
            || (is_recorder_mix_rule(base) && target != AUDIO_MIX_TYPE_RECORDERS)
        {
            return Err(bad("Incompatible rule for mix"));
        }
        let opposite = rule ^ AUDIO_MIX_RULE_EXCLUSION_MASK;
        if rules.contains(&opposite) {
            return Err(bad(
                "AudioMixingRule cannot contain RULE_MATCH_* and RULE_EXCLUDE_* for the same dimension.",
            ));
        }
        rules.push(rule);
        values.push(Value::Parcelable(criterion));
    }
    if count == 0 {
        return Err(bad("Cannot build AudioMixingRule with no rules."));
    }
    Ok(Parcelable::ordered(AUDIO_MIXING_RULE_CLASS, values))
}

fn write_audio_mixing_rule(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    let Parcelable::Ordered { class, values } = value else {
        return Err(bad("AudioMixingRule payload is not an ordered parcelable"));
    };
    if class != AUDIO_MIXING_RULE_CLASS || values.len() < 4 {
        return Err(bad(format!(
            "expected {AUDIO_MIXING_RULE_CLASS} with at least 4 fields, got {class} with {}",
            values.len()
        )));
    }
    let allow_privileged = expect_bool(&values[0])?;
    let voice_allowed = expect_bool(&values[1])?;
    let target = expect_int(&values[2])?;
    let count = expect_int(&values[3])?;
    if count < 0 || values.len() != 4 + count as usize {
        return Err(bad(format!(
            "AudioMixingRule count {count} does not match {} criteria",
            values.len().saturating_sub(4)
        )));
    }
    parcel.write_bool(allow_privileged);
    parcel.write_bool(voice_allowed);
    parcel.write_int32(target);
    parcel.write_int32(count);
    for criterion in &values[4..] {
        write_audio_mix_match_criterion(parcel, expect_parcelable(criterion)?)?;
    }
    Ok(())
}

fn audio_mix_rule_field(rule: &Parcelable, index: usize) -> Result<&Value> {
    let Parcelable::Ordered { class, values } = rule else {
        return Err(bad("AudioMixingRule payload is not an ordered parcelable"));
    };
    if class != AUDIO_MIXING_RULE_CLASS || values.len() < 4 {
        return Err(bad(format!(
            "expected {AUDIO_MIXING_RULE_CLASS} with at least 4 fields, got {class} with {}",
            values.len()
        )));
    }
    Ok(&values[index])
}

fn read_audio_mix(parcel: &mut Parcel) -> Result<Parcelable> {
    let route_flags = parcel.read_int32()?;
    if route_flags == 0 {
        return Err(bad("Illegal empty route flags"));
    }
    if route_flags & AUDIO_MIX_ROUTE_FLAG_SUPPORTED == 0 {
        return Err(bad(format!(
            "Invalid route flags 0x{route_flags:x} when configuring an AudioMix"
        )));
    }
    if route_flags & !AUDIO_MIX_ROUTE_FLAG_SUPPORTED != 0 {
        return Err(bad(format!(
            "Unknown route flags 0x{route_flags:x} when configuring an AudioMix"
        )));
    }
    let callback_flags = parcel.read_int32()?;
    if callback_flags != 0 && callback_flags & AUDIO_MIX_CALLBACK_FLAG_NOTIFY_ACTIVITY == 0 {
        return Err(bad(format!(
            "Illegal callback flags 0x{callback_flags:X}"
        )));
    }
    let mut device_type = parcel.read_int32()?;
    let device_address = parcel.read_string16()?;
    let sample_rate = parcel.read_int32()?;
    let encoding = parcel.read_int32()?;
    let channel_mask = parcel.read_int32()?;
    let raw_format = Parcelable::ordered(
        AUDIO_FORMAT_CLASS,
        vec![
            Value::Int(
                AUDIO_FORMAT_PROPERTY_ENCODING
                    | AUDIO_FORMAT_PROPERTY_SAMPLE_RATE
                    | AUDIO_FORMAT_PROPERTY_CHANNEL_MASK,
            ),
            Value::Int(encoding),
            Value::Int(sample_rate),
            Value::Int(channel_mask),
            Value::Int(0),
        ],
    );
    let format = normalize_audio_mix_format(&raw_format)?;
    let rule = read_audio_mixing_rule(parcel)?;
    let allow_privileged = audio_mix_rule_field(&rule, 0)?.as_bool().unwrap_or(false);
    let target = audio_mix_rule_field(&rule, 2)?.as_int().unwrap_or(AUDIO_MIX_TYPE_PLAYERS);
    if route_flags & AUDIO_MIX_ROUTE_FLAG_LOOP_BACK != 0 {
        if device_type == AUDIO_DEVICE_NONE {
            device_type = if target == AUDIO_MIX_TYPE_RECORDERS {
                AUDIO_DEVICE_IN_REMOTE_SUBMIX
            } else {
                AUDIO_DEVICE_OUT_REMOTE_SUBMIX
            };
        } else if device_type != AUDIO_DEVICE_OUT_REMOTE_SUBMIX
            && device_type != AUDIO_DEVICE_IN_REMOTE_SUBMIX
        {
            return Err(bad(format!(
                "Device {device_type} is not supported for loopback mix."
            )));
        }
    }
    if route_flags & AUDIO_MIX_ROUTE_FLAG_RENDER != 0 {
        if device_type == AUDIO_DEVICE_NONE {
            return Err(bad(
                "Can't have flag ROUTE_FLAG_RENDER without an audio device",
            ));
        }
        if device_type as u32 & AUDIO_DEVICE_BIT_IN != 0 {
            return Err(bad(
                "Input device is not supported with ROUTE_FLAG_RENDER",
            ));
        }
        if target == AUDIO_MIX_TYPE_RECORDERS {
            return Err(bad(
                "ROUTE_FLAG_RENDER/ROUTE_FLAG_LOOP_BACK_RENDER is not supported for non-playback mix rule",
            ));
        }
    }
    if allow_privileged {
        validate_privileged_capture_format(&format)?;
    }
    Ok(Parcelable::ordered(
        AUDIO_MIX_CLASS,
        vec![
            Value::Int(route_flags),
            Value::Int(callback_flags),
            Value::Int(device_type),
            Value::Str(device_address),
            Value::Parcelable(format),
            Value::Parcelable(rule),
            Value::Binder(None),
        ],
    ))
}

fn write_audio_mix(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    let Parcelable::Ordered { class, values } = value else {
        return Err(bad("AudioMix payload is not an ordered parcelable"));
    };
    if class != AUDIO_MIX_CLASS || values.len() != 7 {
        return Err(bad(format!(
            "expected {AUDIO_MIX_CLASS} with 7 fields, got {class} with {}",
            values.len()
        )));
    }
    parcel.write_int32(expect_int(&values[0])?);
    parcel.write_int32(expect_int(&values[1])?);
    parcel.write_int32(expect_int(&values[2])?);
    parcel.write_string16_opt(expect_str(&values[3])?)?;
    let format = expect_parcelable(&values[4])?;
    parcel.write_int32(audio_format_field(format, 2)?);
    parcel.write_int32(audio_format_field(format, 1)?);
    parcel.write_int32(audio_format_field(format, 3)?);
    write_audio_mixing_rule(parcel, expect_parcelable(&values[5])?)?;
    Ok(())
}

fn read_audio_policy_config(parcel: &mut Parcel) -> Result<Parcelable> {
    let count = parcel.read_int32()?;
    if !(0..=AUDIO_POLICY_CONFIG_MAX_MIXES).contains(&count) {
        return Err(bad(format!(
            "AudioPolicyConfig has invalid mix count {count}"
        )));
    }
    let mut values = Vec::with_capacity(count as usize + 1);
    values.push(Value::Int(count));
    for _ in 0..count {
        values.push(Value::Parcelable(read_audio_mix(parcel)?));
    }
    Ok(Parcelable::ordered(AUDIO_POLICY_CONFIG_CLASS, values))
}

fn write_audio_policy_config(parcel: &mut Parcel, values: &[Value]) -> Result<()> {
    if values.is_empty() {
        return Err(bad("AudioPolicyConfig has no mix count field"));
    }
    let count = expect_int(&values[0])?;
    if count < 0 || values.len() != 1 + count as usize {
        return Err(bad(format!(
            "AudioPolicyConfig count {count} does not match {} mixes",
            values.len().saturating_sub(1)
        )));
    }
    parcel.write_int32(count);
    for mix in &values[1..] {
        write_audio_mix(parcel, expect_parcelable(mix)?)?;
    }
    Ok(())
}

fn unsupported(class: &str) -> ServiceError {
    let _ = ErrorCode::UnsupportedAndroidApi;
    ServiceError::UnsupportedParcelable {
        class: class.to_string(),
    }
}

// ---------------------------------------------------------------------------
// generic spec engine
// ---------------------------------------------------------------------------

fn read_size_configuration_buckets(parcel: &mut Parcel) -> Result<Parcelable> {
    let flags = parcel.read_byte()?;
    let mut values = Vec::with_capacity(5);
    values.push(Value::Byte(flags));
    for bit in [0x01_u8, 0x02, 0x04, 0x08] {
        if (flags as u8) & bit != 0 {
            values.push(Value::IntArray(parcel.read_int32_array()?));
        } else {
            values.push(Value::IntArray(None));
        }
    }
    Ok(Parcelable::Ordered {
        class: SIZE_CONFIGURATION_BUCKETS_CLASS.into(),
        values,
    })
}

fn write_size_configuration_buckets(parcel: &mut Parcel, values: &[Value]) -> Result<()> {
    if values.len() != 5 {
        return Err(ServiceError::BadReply {
            interface: "parcelable".into(),
            method: SIZE_CONFIGURATION_BUCKETS_CLASS.into(),
            detail: format!("expected 5 fields, got {}", values.len()),
        });
    }
    let Value::Byte(flags) = values[0] else {
        return Err(bad(format!(
            "expected SizeConfigurationBuckets flags byte, got {:?}",
            values[0]
        )));
    };
    parcel.write_byte(flags);
    for (index, bit) in [0x01_u8, 0x02, 0x04, 0x08].into_iter().enumerate() {
        let array = expect_int_array(&values[index + 1])?;
        let present = (flags as u8) & bit != 0;
        match (present, array) {
            (true, Some(items)) => parcel.write_int32_array(Some(items))?,
            (true, None) => {
                return Err(bad(format!(
                    "SizeConfigurationBuckets flag {bit:#x} set without an array"
                )));
            }
            (false, None) => {}
            (false, Some(_)) => {
                return Err(bad(format!(
                    "SizeConfigurationBuckets flag {bit:#x} clear with an array"
                )));
            }
        }
    }
    Ok(())
}

/// Read a parcelable payload (no `writeTypedObject` presence marker).
///
/// `android.content.Intent` is not a flat field list (it recurses through
/// `selector`/`originalIntent`, and its `ComponentName` has **no** presence
/// word), so it has a dynamic codec of its own — see [`read_intent`].
pub fn read_payload(class: &str, parcel: &mut Parcel) -> Result<Parcelable> {
    read_known_payload(class, parcel)?.ok_or_else(|| unsupported(class))
}

/// [`read_payload`], answering `Ok(None)` with nothing consumed when `class` has
/// no codec. An error always comes from a codec that exists, so a caller that
/// falls back to opaque bytes on `None` cannot hide a bad codec.
fn read_known_payload(class: &str, parcel: &mut Parcel) -> Result<Option<Parcelable>> {
    if class == INTENT_CLASS {
        return read_intent(parcel).map(Some);
    }
    if class == PARCELED_LIST_SLICE {
        return read_parceled_list_slice(parcel).map(Some);
    }
    if class == ICON_CLASS {
        return read_icon(parcel).map(Some);
    }
    if class == BITMAP_CLASS {
        return read_bitmap(parcel).map(Some);
    }
    if class == REMOTE_INPUT_CLASS {
        return read_remote_input(parcel).map(Some);
    }
    if class == REMOTE_VIEWS_CLASS {
        return read_remote_views(parcel, true).map(Some);
    }
    if class == PENDING_HOST_UPDATE_CLASS {
        return read_pending_host_update(parcel).map(Some);
    }
    if class == INTENT_SENDER_CLASS {
        return Ok(Some(Parcelable::ordered(
            INTENT_SENDER_CLASS,
            vec![Value::Binder(parcel.read_strong_binder()?)],
        )));
    }
    if class == CLIP_DATA_PARCEL_CLASS {
        return read_clip_parcelable(parcel).map(Some);
    }
    if class == AUDIO_ATTRIBUTES_CLASS {
        return read_audio_attributes(parcel).map(Some);
    }
    if class == AUDIO_PLAYBACK_CONFIGURATION_CLASS {
        return read_audio_playback_configuration(parcel).map(Some);
    }
    if class == AUDIO_RECORDING_CONFIGURATION_CLASS {
        return read_audio_recording_configuration(parcel).map(Some);
    }
    if class == AUDIO_FORMAT_CLASS {
        return read_audio_format(parcel).map(Some);
    }
    if class == AUDIO_MIX_MATCH_CRITERION_CLASS {
        return read_audio_mix_match_criterion(parcel).map(Some);
    }
    if class == AUDIO_MIXING_RULE_CLASS {
        return read_audio_mixing_rule(parcel).map(Some);
    }
    if class == AUDIO_MIX_CLASS {
        return read_audio_mix(parcel).map(Some);
    }
    if class == AUDIO_POLICY_CONFIG_CLASS {
        return read_audio_policy_config(parcel).map(Some);
    }
    if class == SYNC_NOTED_APP_OP_CLASS {
        return read_sync_noted_app_op(parcel).map(Some);
    }
    if class == PACKAGE_OPS_CLASS {
        return read_app_ops_package_ops(parcel).map(Some);
    }
    if class == SIZE_CONFIGURATION_BUCKETS_CLASS {
        return read_size_configuration_buckets(parcel).map(Some);
    }
    // PIFILLIN: a `Location` travels in a `PendingIntent` fill-in's extras
    // (`LocationManager.KEY_LOCATION_CHANGED`), so the codec has to read and
    // write it. The layout lives in the `location` module next to the writer the
    // `ILocationListener` path already uses.
    if class == crate::modules::location::LOCATION_CLASS {
        return crate::modules::location::read_location_value(parcel).map(Some);
    }
    if class == PARCELABLE_IBINDER_CLASS || class == IBINDER_PARCELABLE_CLASS {
        let value = read_field(FieldOp::Binder, parcel)?;
        return Ok(Some(Parcelable::Ordered {
            class: class.to_string(),
            values: vec![value],
        }));
    }
    if class == SIZE_CONFIGURATION_BUCKETS_CLASS {
        let flags = parcel.read_byte()?;
        let mut values = vec![Value::Byte(flags)];
        for bit in 0..4 {
            if flags & (1 << bit) == 0 {
                values.push(Value::IntArray(None));
            } else {
                values.push(Value::IntArray(parcel.read_int32_array()?));
            }
        }
        return Ok(Some(Parcelable::Ordered {
            class: class.to_string(),
            values,
        }));
    }
    if class == RECENT_TASK_INFO_CLASS {
        let mut values = Vec::with_capacity(RECENT_TASK_INFO_FIELDS.len());
        for field in RECENT_TASK_INFO_FIELDS {
            values.push(read_field(*field, parcel)?);
        }
        return Ok(Some(Parcelable::Ordered {
            class: class.to_string(),
            values,
        }));
    }
    if class == RUNNING_TASK_INFO_CLASS {
        let mut values = Vec::with_capacity(RECENT_TASK_INFO_FIELDS.len() - 5);
        values.push(read_field(FieldOp::Int, parcel)?);
        for field in &RECENT_TASK_INFO_FIELDS[6..] {
            values.push(read_field(*field, parcel)?);
        }
        return Ok(Some(Parcelable::Ordered {
            class: class.to_string(),
            values,
        }));
    }
    let Some(spec) = spec_for(class) else {
        return Ok(None);
    };
    let mut values = Vec::with_capacity(spec.fields.len());
    let trace = std::env::var_os("RAYDO_PARCEL_TRACE").is_some();
    for (i, field) in spec.fields.iter().enumerate() {
        let before = parcel.data_position();
        let v = read_field(*field, parcel)?;
        if trace {
            eprintln!(
                "  [{class} {i}] {field:?} {before}..{} = {v:?}",
                parcel.data_position()
            );
        }
        values.push(v);
    }
    Ok(Some(Parcelable::Ordered {
        class: class.to_string(),
        values,
    }))
}

/// Write a parcelable payload (no `writeTypedObject` presence marker).
pub fn write_payload(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    let Parcelable::Ordered { class, values } = value else {
        return Err(ServiceError::BadReply {
            interface: "parcelable".into(),
            method: class_of(value).into(),
            detail: "the payload is null, an fd or opaque".into(),
        });
    };
    if class == INTENT_CLASS {
        return write_intent(parcel, value);
    }
    if class == PARCELED_LIST_SLICE {
        return write_parceled_list_slice(parcel, value);
    }
    if class == ICON_CLASS {
        return write_icon(parcel, value);
    }
    if class == BITMAP_CLASS {
        return write_bitmap(parcel, value);
    }
    if class == REMOTE_INPUT_CLASS {
        return write_remote_input(parcel, value);
    }
    if class == REMOTE_VIEWS_CLASS {
        return write_remote_views(parcel, value, true);
    }
    if class == PENDING_HOST_UPDATE_CLASS {
        return write_pending_host_update(parcel, value);
    }
    if class == INTENT_SENDER_CLASS {
        let binder = match values.first() {
            Some(Value::Binder(binder)) => *binder,
            _ => {
                return Err(ServiceError::BadReply {
                    interface: "parcelable".into(),
                    method: class.clone(),
                    detail: "expected an IntentSender binder".into(),
                })
            }
        };
        parcel.write_strong_binder_opt(binder);
        return Ok(());
    }
    if class == CLIP_DATA_PARCEL_CLASS {
        return write_clip_parcelable(parcel, value);
    }
    if class == PARCELABLE_IBINDER_CLASS || class == IBINDER_PARCELABLE_CLASS {
        if values.len() != 1 {
            return Err(ServiceError::BadReply {
                interface: "parcelable".into(),
                method: class.clone(),
                detail: format!("expected 1 fields, got {}", values.len()),
            });
        }
        return write_field(FieldOp::Binder, parcel, &values[0]);
    }
    if class == SIZE_CONFIGURATION_BUCKETS_CLASS {
        let Value::Byte(flags) = values.first().cloned().unwrap_or(Value::Unit) else {
            return Err(ServiceError::BadReply {
                interface: "parcelable".into(),
                method: class.clone(),
                detail: "expected a flags byte".into(),
            });
        };
        if values.len() != 5 {
            return Err(ServiceError::BadReply {
                interface: "parcelable".into(),
                method: class.clone(),
                detail: format!("expected 5 fields, got {}", values.len()),
            });
        }
        let arrays: Vec<Option<&[i32]>> = values[1..]
            .iter()
            .map(|value| match value {
                Value::IntArray(array) => Ok(array.as_deref()),
                _ => Err(ServiceError::BadReply {
                    interface: "parcelable".into(),
                    method: class.clone(),
                    detail: "expected an int array".into(),
                }),
            })
            .collect::<Result<_>>()?;
        let present = arrays
            .iter()
            .enumerate()
            .fold(0u8, |mask, (bit, array)| {
                if array.is_some() { mask | (1 << bit) } else { mask }
            });
        if (flags as u8) & 0x0f != present {
            return Err(ServiceError::BadReply {
                interface: "parcelable".into(),
                method: class.clone(),
                detail: "array presence does not match the flags byte".into(),
            });
        }
        parcel.write_byte(flags);
        for array in arrays.iter().flatten() {
            parcel.write_int32_array(Some(*array))?;
        }
        return Ok(());
    }
    if class == RECENT_TASK_INFO_CLASS {
        if values.len() != RECENT_TASK_INFO_FIELDS.len() {
            return Err(ServiceError::BadReply {
                interface: "parcelable".into(),
                method: class.clone(),
                detail: format!(
                    "expected {} fields, got {}",
                    RECENT_TASK_INFO_FIELDS.len(),
                    values.len()
                ),
            });
        }
        for (field, value) in RECENT_TASK_INFO_FIELDS.iter().zip(values) {
            write_field(*field, parcel, value)?;
        }
        return Ok(());
    }
    if class == RUNNING_TASK_INFO_CLASS {
        if values.len() != RECENT_TASK_INFO_FIELDS.len() - 5 {
            return Err(ServiceError::BadReply {
                interface: "parcelable".into(),
                method: class.clone(),
                detail: format!(
                    "expected {} fields, got {}",
                    RECENT_TASK_INFO_FIELDS.len() - 5,
                    values.len()
                ),
            });
        }
        write_field(FieldOp::Int, parcel, &values[0])?;
        for (field, value) in RECENT_TASK_INFO_FIELDS[6..].iter().zip(&values[1..]) {
            write_field(*field, parcel, value)?;
        }
        return Ok(());
    }
    if class == AUDIO_ATTRIBUTES_CLASS {
        return write_audio_attributes(parcel, value);
    }
    if class == AUDIO_PLAYBACK_CONFIGURATION_CLASS {
        return write_audio_playback_configuration(parcel, values);
    }
    if class == AUDIO_RECORDING_CONFIGURATION_CLASS {
        return write_audio_recording_configuration(parcel, values);
    }
    if class == AUDIO_FORMAT_CLASS {
        return write_audio_format(parcel, value);
    }
    if class == AUDIO_MIX_MATCH_CRITERION_CLASS {
        return write_audio_mix_match_criterion(parcel, value);
    }
    if class == AUDIO_MIXING_RULE_CLASS {
        return write_audio_mixing_rule(parcel, value);
    }
    if class == AUDIO_MIX_CLASS {
        return write_audio_mix(parcel, value);
    }
    if class == AUDIO_POLICY_CONFIG_CLASS {
        return write_audio_policy_config(parcel, values);
    }
    if class == SYNC_NOTED_APP_OP_CLASS {
        return write_sync_noted_app_op(parcel, value);
    }
    if class == PACKAGE_OPS_CLASS {
        return write_app_ops_package_ops(parcel, value);
    }
    if class == SIZE_CONFIGURATION_BUCKETS_CLASS {
        return write_size_configuration_buckets(parcel, values);
    }
    if class == crate::modules::location::LOCATION_CLASS {
        return crate::modules::location::write_location_value(parcel, value);
    }
    let spec = spec_for(class).ok_or_else(|| unsupported(class))?;
    if values.len() != spec.fields.len() {
        return Err(ServiceError::BadReply {
            interface: "parcelable".into(),
            method: class.clone(),
            detail: format!(
                "expected {} fields, got {}",
                spec.fields.len(),
                values.len()
            ),
        });
    }
    for (field, value) in spec.fields.iter().zip(values) {
        write_field(*field, parcel, value)?;
    }
    Ok(())
}

fn class_of(p: &Parcelable) -> &str {
    p.class().unwrap_or("null")
}

/// Read `TextUtils.writeToParcel`: an `int` kind (`1` plain, `0` a `Spanned`),
/// then a `String8`. A `Spanned` carries spans as `[type word][span payload]
/// [start][end][flags]` until the `0` terminator. The text itself is enough for
/// the clipboard facts; each span payload is skipped by the same field order as
/// the framework span class writes it (`TextUtils$1.createFromParcel`).
pub(crate) fn read_char_sequence(parcel: &mut Parcel) -> Result<Option<String>> {
    match parcel.read_int32()? {
        1 => Ok(parcel.read_string8()?),
        0 => {
            let text = parcel.read_string8()?;
            loop {
                let span_type = parcel.read_int32()?;
                if span_type == 0 {
                    return Ok(text);
                }
                if !(1..=29).contains(&span_type) {
                    return Err(unsupported(&format!(
                        "android.text.Spanned (span type {span_type})"
                    )));
                }
                skip_span_payload(parcel, span_type)?;
                let _start = parcel.read_int32()?;
                let _end = parcel.read_int32()?;
                let _flags = parcel.read_int32()?;
            }
            Ok(text)
        }
        _ => Err(unsupported("android.text.Spanned")),
    }
}

/// Skip one `ParcelableSpan.writeToParcelInternal` payload. `span_type` is the
/// id `TextUtils.writeToParcel` wrote from `ParcelableSpan.getSpanTypeIdInternal`
/// and `TextUtils$1.createFromParcel` switches on.
fn skip_span_payload(parcel: &mut Parcel, span_type: i32) -> Result<()> {
    match span_type {
        // AlignmentSpan$Standard: writeString
        1 => {
            let _ = parcel.read_string16()?;
        }
        // ForegroundColorSpan, BackgroundColorSpan: writeInt
        2 | 12 => {
            let _ = parcel.read_int32()?;
        }
        // RelativeSizeSpan, ScaleXSpan: writeFloat
        3 | 4 => {
            let _ = parcel.read_float()?;
        }
        // StrikethroughSpan, UnderlineSpan, SuperscriptSpan, SubscriptSpan
        5 | 6 | 14 | 15 => {}
        // StyleSpan: writeInt, writeInt
        7 => {
            let _ = parcel.read_int32()?;
            let _ = parcel.read_int32()?;
        }
        // BulletSpan: writeInt x4
        8 => {
            for _ in 0..4 {
                let _ = parcel.read_int32()?;
            }
        }
        // QuoteSpan: writeInt x3
        9 => {
            for _ in 0..3 {
                let _ = parcel.read_int32()?;
            }
        }
        // LeadingMarginSpan$Standard: writeInt x2
        10 => {
            let _ = parcel.read_int32()?;
            let _ = parcel.read_int32()?;
        }
        // URLSpan, TypefaceSpan: writeString
        11 | 13 => {
            let _ = parcel.read_string16()?;
        }
        // AbsoluteSizeSpan: writeInt x2
        16 => {
            let _ = parcel.read_int32()?;
            let _ = parcel.read_int32()?;
        }
        // TextAppearanceSpan: string, style, size, two nullable ColorStateList
        // payloads, LeakyTypefaceStorage (two ints), weight, nullable LocaleList
        // parcelable, 3 floats, shadow color, 3 booleans, letter spacing, 2 strings.
        17 => {
            let _ = parcel.read_string16()?;
            let _ = parcel.read_int32()?;
            let _ = parcel.read_int32()?;
            for _ in 0..2 {
                if parcel.read_int32()? != 0 {
                    skip_color_state_list(parcel)?;
                }
            }
            let _ = parcel.read_int32()?;
            let _ = parcel.read_int32()?;
            let _ = parcel.read_int32()?;
            if let Some(class) = parcel.read_string16()? {
                if class != "android.os.LocaleList" {
                    return Err(unsupported(&format!(
                        "android.text.style.TextAppearanceSpan ({class})"
                    )));
                }
                let _ = parcel.read_string8()?;
            }
            for _ in 0..3 {
                let _ = parcel.read_float()?;
            }
            let _ = parcel.read_int32()?;
            for _ in 0..3 {
                let _ = parcel.read_bool()?;
            }
            let _ = parcel.read_float()?;
            let _ = parcel.read_string16()?;
            let _ = parcel.read_string16()?;
        }
        // Annotation: writeString x2
        18 => {
            let _ = parcel.read_string16()?;
            let _ = parcel.read_string16()?;
        }
        // SuggestionSpan: string array, int, two strings, then four
        // (int, float) pairs.
        19 => {
            let _ = parcel.read_string16_array()?;
            let _ = parcel.read_int32()?;
            let _ = parcel.read_string16()?;
            let _ = parcel.read_string16()?;
            for _ in 0..4 {
                let _ = parcel.read_int32()?;
                let _ = parcel.read_float()?;
            }
        }
        // SpellCheckSpan, SuggestionRangeSpan, AccessibilityClickableSpan,
        // LineBackgroundSpan$Standard, LineHeightSpan$Standard: writeInt
        20 | 21 | 25 | 27 | 28 => {
            let _ = parcel.read_int32()?;
        }
        // EasyEditSpan: writeParcelable(PendingIntent), then writeByte. A null
        // intent is the common shape; a non-null PendingIntent is refused.
        22 => {
            if parcel.read_string16()?.is_some() {
                return Err(unsupported(
                    "android.text.style.EasyEditSpan (non-null PendingIntent)",
                ));
            }
            let _ = parcel.read_byte()?;
        }
        // LocaleSpan: LocaleList.writeToParcel (one String8)
        23 => {
            let _ = parcel.read_string8()?;
        }
        // TtsSpan: writeString, writePersistableBundle
        24 => {
            let _ = parcel.read_string16()?;
            let _ = read_bundle(parcel)?;
        }
        // AccessibilityURLSpan: URLSpan.writeToParcelInternal (string) followed
        // by AccessibilityClickableSpan.writeToParcel (int).
        26 => {
            let _ = parcel.read_string16()?;
            let _ = parcel.read_int32()?;
        }
        // AccessibilityReplacementSpan: nested writeCharSequence.
        29 => {
            let _ = read_char_sequence(parcel)?;
        }
        _ => return Err(unsupported(&format!("android.text.Spanned (span type {span_type})"))),
    }
    Ok(())
}

/// Skip a `ColorStateList.writeToParcel` payload: the state-spec count, each
/// `int[]` state spec, then the colors `int[]`.
fn skip_color_state_list(parcel: &mut Parcel) -> Result<()> {
    let count = parcel.read_int32()?;
    if count < 0 {
        return Err(ServiceError::BadRequest {
            interface: "android.content.res.ColorStateList".into(),
            method: "readFromParcel".into(),
            detail: format!("negative ColorStateList state count {count}"),
        });
    }
    for _ in 0..count {
        let _ = parcel.read_int32_array()?;
    }
    let _ = parcel.read_int32_array()?;
    Ok(())
}

fn read_field(field: FieldOp, parcel: &mut Parcel) -> Result<Value> {
    Ok(match field {
        FieldOp::Int => Value::Int(parcel.read_int32()?),
        FieldOp::Long => Value::Long(parcel.read_int64()?),
        FieldOp::Float => Value::Float(parcel.read_float()?),
        FieldOp::Double => Value::Double(parcel.read_double()?),
        FieldOp::Bool => Value::Bool(parcel.read_bool()?),
        FieldOp::Byte => Value::Byte(parcel.read_byte()?),
        FieldOp::Char => Value::Char(parcel.read_char()?),
        FieldOp::Str16 => Value::Str(parcel.read_string16()?),
        FieldOp::CharSequence => Value::Str(read_char_sequence(parcel)?),
        FieldOp::Str8 => Value::Str8(parcel.read_string8()?),
        FieldOp::StringArray => Value::StringArray(parcel.read_string16_array()?),
        FieldOp::String8Array => Value::StringArray(parcel.read_string8_array()?),
        FieldOp::StringList => Value::StringList(parcel.read_string16_array()?),
        FieldOp::IntArray => Value::IntArray(parcel.read_int32_array()?),
        FieldOp::LongArray => Value::LongArray(parcel.read_int64_array()?),
        FieldOp::FloatArray => Value::FloatArray(parcel.read_float_array()?),
        FieldOp::ByteArray => Value::ByteArray(parcel.read_byte_array()?),
        FieldOp::Address => {
            let bytes = parcel.read_byte_array()?;
            if bytes.as_ref().is_some_and(|b| b.len() == 16) {
                // IPv6: the writer emits the scope-id marker and value.
                let _has_scope = parcel.read_bool()?;
                let _scope = parcel.read_int32()?;
            }
            Value::ByteArray(bytes)
        }
        FieldOp::Raw => {
            // The native `KeyCharacterMap` payload has no wire length, but it is
            // self-describing (`libs/input/KeyCharacterMap.cpp`): deviceId,
            // hasMap, cstring name, type, overlay, key records and three remap
            // tables. Walk it so a captured `InputDevice` reply is decodable
            // (the replay oracle) and hand the bytes back verbatim.
            let start = parcel.data_position();
            skip_native_key_character_map(parcel)?;
            let end = parcel.data_position();
            let all = parcel.marshall();
            if end > all.len() || start > end {
                return Err(unsupported("native KeyCharacterMap (truncated)"));
            }
            Value::ByteArray(Some(all[start..end].to_vec()))
        }
        FieldOp::SparseArray => {
            let n = parcel.read_int32()?;
            if n < 0 {
                Value::Skipped
            } else if n == 0 {
                Value::List(Some(Vec::new()))
            } else {
                let mut entries = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    let key = parcel.read_int32()?;
                    let tag = parcel.read_int32()?;
                    if tag != 18 {
                        return Err(unsupported("android.util.SparseArray"));
                    }
                    let len = parcel.read_int32()?;
                    let mut arr = Vec::new();
                    if len > 0 {
                        arr.reserve(len as usize);
                        for _ in 0..len {
                            arr.push(parcel.read_int32()?);
                        }
                    }
                    entries.push((key, arr));
                }
                Value::SparseIntArray(Some(entries))
            }
        }
        FieldOp::Bundle => Value::Bundle(read_bundle(parcel)?),
        FieldOp::Fd => Value::RawFd(read_fd(parcel)?.map(RawFdValue)),
        FieldOp::Binder => Value::Binder(parcel.read_strong_binder()?),
        FieldOp::TypedArray(class) => {
            let n = parcel.read_int32()?;
            if n < 0 {
                Value::List(None)
            } else {
                let n = n as usize;
                // Each typed payload occupies at least one byte, so a count
                // larger than the remaining payload is malformed. Bound it
                // before `with_capacity` (host-safety, HONESTY_AUDIT #3).
                if n > parcel.remaining() {
                    return Err(ParcelError::BadLength {
                        len: n,
                        max: parcel.remaining(),
                    }
                    .into());
                }
                let mut out = Vec::with_capacity(n);
                for _ in 0..n {
                    // `Parcel.writeTypedArray` writes each element with
                    // `writeTypedObject`: a 4-byte presence marker (`0` null,
                    // `1` present) before the payload. The writer below emits
                    // that marker, so the reader must consume it; reading the
                    // payload directly desynchronised every element after the
                    // first and only stayed invisible while all typed arrays in
                    // the replies were empty (count `-1`).
                    if parcel.read_int32()? == 0 {
                        out.push(Value::Parcelable(Parcelable::Null));
                    } else {
                        out.push(Value::Parcelable(read_payload(class, parcel)?));
                    }
                }
                Value::List(Some(out))
            }
        }
        FieldOp::Nested(class) => Value::Parcelable(read_payload(class, parcel)?),
        FieldOp::ParcelableList(class) => {
            let n = parcel.read_int32()?;
            if n < 0 {
                Value::List(None)
            } else {
                let n = n as usize;
                if n > parcel.remaining() {
                    return Err(ParcelError::BadLength {
                        len: n,
                        max: parcel.remaining(),
                    }
                    .into());
                }
                let mut out = Vec::with_capacity(n);
                for _ in 0..n {
                    let name = parcel.read_string16()?;
                    match name {
                        None => out.push(Value::Parcelable(Parcelable::Null)),
                        Some(actual) => {
                            let _ = class;
                            out.push(Value::Parcelable(read_payload(&actual, parcel)?));
                        }
                    }
                }
                Value::List(Some(out))
            }
        }
        FieldOp::OptParcelableList(class) => {
            let prealloc = parcel.read_int32()?;
            if prealloc < 0 {
                Value::List(None)
            } else {
                let n = parcel.read_int32()?;
                if n < 0 {
                    return Err(bad(format!(
                        "optional parcelable list has a negative list count ({n})"
                    )));
                }
                let n = n as usize;
                if n > parcel.remaining() {
                    return Err(ParcelError::BadLength {
                        len: n,
                        max: parcel.remaining(),
                    }
                    .into());
                }
                let mut out = Vec::with_capacity(n);
                for _ in 0..n {
                    let name = parcel.read_string16()?;
                    match name {
                        None => out.push(Value::Parcelable(Parcelable::Null)),
                        Some(actual) => {
                            let _ = class;
                            out.push(Value::Parcelable(read_payload(&actual, parcel)?));
                        }
                    }
                }
                Value::List(Some(out))
            }
        }
        FieldOp::SizedBlob => {
            let size = parcel.read_int32()?;
            if size < 0 {
                return Err(bad(format!("negative sized blob ({size})")));
            }
            let size = usize::try_from(size).map_err(|_| bad("sized blob too large"))?;
            if size > parcel.remaining() {
                return Err(ParcelError::BadLength {
                    len: size,
                    max: parcel.remaining(),
                }
                .into());
            }
            Value::ByteArray(Some(parcel.read_raw_bytes(size)?))
        }
        FieldOp::Dynamic => Value::Dynamic(read_dynamic(parcel)?),
        FieldOp::Cond(fields) => {
            let present = parcel.read_int32()? != 0;
            let mut values = Vec::new();
            if present {
                for field in fields {
                    values.push(read_field(*field, parcel)?);
                }
            }
            Value::Cond { present, values }
        }
        FieldOp::ComponentUnion => {
            let class = match parcel.read_int32()? {
                0 => None,
                1 => Some("android.content.pm.ActivityInfo"),
                2 => Some("android.content.pm.ServiceInfo"),
                3 => Some("android.content.pm.ProviderInfo"),
                other => return Err(bad(format!("ResolveInfo component marker {other}"))),
            };
            match class {
                Some(class) => Value::Cond {
                    present: true,
                    values: vec![Value::Parcelable(read_payload(class, parcel)?)],
                },
                None => Value::Cond {
                    present: false,
                    values: Vec::new(),
                },
            }
        }
        FieldOp::BoolCond(fields) => {
            let present = parcel.read_bool()?;
            let mut values = Vec::new();
            if present {
                for field in fields {
                    values.push(read_field(*field, parcel)?);
                }
            }
            Value::Cond { present, values }
        }
        FieldOp::ByteCond(fields) => {
            let present = parcel.read_byte()? != 0;
            let mut values = Vec::new();
            if present {
                for field in fields {
                    values.push(read_field(*field, parcel)?);
                }
            }
            Value::Cond { present, values }
        }
        FieldOp::BoolCond(fields) => {
            let present = parcel.read_bool()?;
            let mut values = Vec::new();
            if present {
                for field in fields {
                    values.push(read_field(*field, parcel)?);
                }
            }
            Value::Cond { present, values }
        }
        FieldOp::PersistableBundle => Value::Bundle(read_bundle(parcel)?),
        FieldOp::TypedList(class) => {
            let n = parcel.read_int32()?;
            if n < 0 {
                Value::List(None)
            } else {
                let n = n as usize;
                if n > parcel.remaining() {
                    return Err(ParcelError::BadLength {
                        len: n,
                        max: parcel.remaining(),
                    }
                    .into());
                }
                let mut out = Vec::with_capacity(n);
                for _ in 0..n {
                    if parcel.read_int32()? == 0 {
                        out.push(Value::Parcelable(Parcelable::Null));
                    } else {
                        out.push(Value::Parcelable(read_payload(class, parcel)?));
                    }
                }
                Value::List(Some(out))
            }
        }
        FieldOp::Interface => Value::Binder(parcel.read_strong_binder()?),
        FieldOp::CountedTyped(class) => {
            let n = parcel.read_int32()?;
            if n < 0 {
                Value::List(None)
            } else {
                let n = n as usize;
                if n > parcel.remaining() {
                    return Err(ParcelError::BadLength {
                        len: n,
                        max: parcel.remaining(),
                    }
                    .into());
                }
                let mut out = Vec::with_capacity(n);
                for _ in 0..n {
                    if parcel.read_int32()? == 0 {
                        out.push(Value::Parcelable(Parcelable::Null));
                    } else {
                        out.push(Value::Parcelable(read_payload(class, parcel)?));
                    }
                }
                Value::List(Some(out))
            }
        }
        FieldOp::Unsupported(class) => return Err(unsupported(class)),

        FieldOp::StaticComponentName => match parcel.read_string16()? {
            None => Value::Parcelable(Parcelable::Null),
            Some(package) => {
                let class = parcel.read_string16()?;
                Value::Parcelable(Parcelable::ordered(
                    COMPONENT_CLASS,
                    vec![Value::Str(Some(package)), Value::Str(class)],
                ))
            }
        },
        FieldOp::Icon => Value::Parcelable(read_icon(parcel)?),
        FieldOp::ArraySet => {
            let n = parcel.read_int32()?;
            if n < 0 {
                Value::List(None)
            } else {
                let n = n as usize;
                if n > parcel.remaining() {
                    return Err(ParcelError::BadLength {
                        len: n,
                        max: parcel.remaining(),
                    }
                    .into());
                }
                let mut out = Vec::with_capacity(n);
                for _ in 0..n {
                    match read_dynamic(parcel)? {
                        crate::value::DynamicValue::Parcelable(p) => {
                            out.push(Value::Parcelable(p));
                        }
                        crate::value::DynamicValue::String(s) => out.push(Value::Str(s)),
                        crate::value::DynamicValue::Null => out.push(Value::Skipped),
                        other => {
                            return Err(bad(format!(
                                "writeArraySet element {other:?} is not supported"
                            )))
                        }
                    }
                }
                Value::List(Some(out))
            }
        }
        FieldOp::Cutout => read_cutout(parcel)?,
        FieldOp::CountedNested(class) => {
            let n = parcel.read_int32()?;
            if n < 0 {
                Value::List(None)
            } else {
                let n = n as usize;
                if n > parcel.remaining() {
                    return Err(ParcelError::BadLength {
                        len: n,
                        max: parcel.remaining(),
                    }
                    .into());
                }
                let mut out = Vec::with_capacity(n);
                for _ in 0..n {
                    out.push(Value::Parcelable(read_payload(class, parcel)?));
                }
                Value::List(Some(out))
            }
        }
        FieldOp::Counted(inner) => {
            let n = parcel.read_int32()?;
            if n < 0 {
                Value::List(None)
            } else {
                let n = n as usize;
                if n > parcel.remaining() {
                    return Err(ParcelError::BadLength {
                        len: n,
                        max: parcel.remaining(),
                    }
                    .into());
                }
                let mut out = Vec::with_capacity(n);
                for _ in 0..n {
                    let mut values = Vec::with_capacity(inner.len());
                    for f in inner {
                        values.push(read_field(*f, parcel)?);
                    }
                    out.push(Value::Cond {
                        present: true,
                        values,
                    });
                }
                Value::List(Some(out))
            }
        }
        FieldOp::ValueList => {
            let n = parcel.read_int32()?;
            if n < 0 {
                Value::List(None)
            } else {
                let n = n as usize;
                if n > parcel.remaining() {
                    return Err(ParcelError::BadLength {
                        len: n,
                        max: parcel.remaining(),
                    }
                    .into());
                }
                let mut out = Vec::with_capacity(n);
                for _ in 0..n {
                    out.push(Value::Dynamic(read_dynamic(parcel)?));
                }
                Value::List(Some(out))
            }
        }
        FieldOp::Named(class) | FieldOp::IgnoredNamed(class) => {
            let name = parcel.read_string16()?;
            match name {
                None => Value::NamedParcelable(Parcelable::Null),
                Some(actual) => {
                    let payload =
                        read_payload(&actual, parcel).map_err(|_| unsupported(&actual))?;
                    let _ = class;
                    Value::NamedParcelable(payload)
                }
            }
        }
        FieldOp::Typed(class) | FieldOp::IgnoredTyped(class) => {
            let present = parcel.read_int32()?;
            if present == 0 {
                Value::TypedObject(Parcelable::Null)
            } else if class == "android.os.IBinder" {
                let binder = parcel.read_strong_binder()?;
                Value::TypedObject(Parcelable::Ordered {
                    class: class.to_string(),
                    values: vec![Value::Int(binder.map(|b| b.0 as i32).unwrap_or(-1))],
                })
            } else {
                Value::TypedObject(read_payload(class, parcel)?)
            }
        }
    })
}

/// Skip one native `KeyCharacterMap` payload (`nativeReadFromParcel` ->
/// `KeyCharacterMap::readFromParcel`), with count bounds so a corrupt parcel is
/// a structured error, never a long loop.
fn skip_native_key_character_map(parcel: &mut Parcel) -> Result<()> {
    const MAX_KEYS: i32 = 8192;
    let _device_id = parcel.read_int32()?;
    let has_map = parcel.read_int32()?;
    if has_map == 0 {
        return Ok(());
    }
    // cstring: raw bytes + NUL, 4-byte padded (`Parcel::readCString` scans).
    let start = parcel.data_position();
    let data = parcel.marshall();
    let nul = data[start..]
        .iter()
        .position(|b| *b == 0)
        .ok_or_else(|| bad("native KeyCharacterMap: unterminated load file name"))?;
    let padded = (nul + 1 + 3) & !3;
    parcel.set_data_position(start + padded);
    let keyboard_type = parcel.read_int32()?;
    if !(0..=6).contains(&keyboard_type) {
        return Err(bad("native KeyCharacterMap: bad keyboard type"));
    }
    let _overlay = parcel.read_int32()?;
    let num_keys = parcel.read_int32()?;
    if !(0..=MAX_KEYS).contains(&num_keys) {
        return Err(bad("native KeyCharacterMap: bad key count"));
    }
    for _ in 0..num_keys {
        let _key_code = parcel.read_int32()?;
        let _label = parcel.read_int32()?;
        let _number = parcel.read_int32()?;
        loop {
            match parcel.read_int32()? {
                0 => break,
                1 => {
                    let _meta = parcel.read_int32()?;
                    let _character = parcel.read_int32()?;
                    let _fallback = parcel.read_int32()?;
                    let _replacement = parcel.read_int32()?;
                }
                _ => return Err(bad("native KeyCharacterMap: bad behaviour marker")),
            }
        }
    }
    for _ in 0..3 {
        let count = parcel.read_int32()?;
        if count < 0 || count as usize > parcel.remaining() / 8 {
            return Err(bad("native KeyCharacterMap: bad remap table count"));
        }
        for _ in 0..count {
            let _from = parcel.read_int32()?;
            let _to = parcel.read_int32()?;
        }
    }
    Ok(())
}

fn write_field(field: FieldOp, parcel: &mut Parcel, value: &Value) -> Result<()> {
    match field {
        FieldOp::Int => parcel.write_int32(expect_int(value)?),
        FieldOp::Long => parcel.write_int64(expect_long(value)?),
        FieldOp::Float => parcel.write_float(expect_float(value)?),
        FieldOp::Double => parcel.write_double(expect_double(value)?),
        FieldOp::Bool => parcel.write_bool(expect_bool(value)?),
        FieldOp::Byte => parcel.write_byte(expect_byte(value)?),
        FieldOp::Char => parcel.write_char(expect_char(value)?),
        FieldOp::Str16 => parcel.write_string16_opt(expect_str(value)?)?,
        FieldOp::CharSequence => {
            parcel.write_int32(1);
            parcel.write_string8_opt(expect_str(value)?)?;
        }
        FieldOp::Str8 => parcel.write_string8_opt(expect_str(value)?)?,
        FieldOp::StringArray => {
            let arr = expect_string_array(value)?;
            let refs: Option<Vec<Option<&str>>> =
                arr.map(|v| v.iter().map(|s| s.as_deref()).collect());
            parcel.write_string16_array_nullable(refs.as_deref())?;
        }
        FieldOp::String8Array => {
            let arr = expect_string_array(value)?;
            let refs: Option<Vec<Option<&str>>> =
                arr.map(|v| v.iter().map(|s| s.as_deref()).collect());
            parcel.write_string8_array(refs.as_deref())?;
        }
        FieldOp::StringList => {
            let items = expect_string_list(value)?;
            let refs: Option<Vec<&str>> =
                items.map(|v| v.iter().map(|s| s.as_deref().unwrap_or("")).collect());
            parcel.write_string16_array(refs.as_deref())?;
        }
        FieldOp::IntArray => parcel.write_int32_array(expect_int_array(value)?)?,
        FieldOp::LongArray => parcel.write_int64_array(expect_long_array(value)?)?,
        FieldOp::FloatArray => parcel.write_float_array(expect_float_array(value)?)?,
        FieldOp::ByteArray => parcel.write_byte_array(expect_byte_array(value)?)?,
        FieldOp::Address => match value {
            // A null (and, at 4 bytes, an IPv4 address) is bytes-only.
            Value::ByteArray(None) => parcel.write_byte_array(None)?,
            Value::ByteArray(Some(bytes)) if bytes.len() != 16 => {
                parcel.write_byte_array(Some(bytes))?;
            }
            _ => return Err(unsupported("android.net.Inet6Address scope id")),
        },
        FieldOp::Raw => {
            let bytes = expect_byte_array(value)?.ok_or_else(|| ServiceError::BadReply {
                interface: "parcelable".into(),
                method: "raw payload".into(),
                detail: "null raw bytes".into(),
            })?;
            if bytes.len() % 4 != 0 {
                return Err(ServiceError::BadReply {
                    interface: "parcelable".into(),
                    method: "raw payload".into(),
                    detail: format!("raw payload is {} bytes, not 4-byte aligned", bytes.len()),
                });
            }
            let mut source = Parcel::new();
            source.unmarshall(bytes);
            parcel.append_from(&source, 0, bytes.len())?;
        }
        FieldOp::SparseArray => match value {
            Value::Skipped | Value::List(None) | Value::SparseIntArray(None) => {
                parcel.write_int32(-1)
            }
            Value::List(Some(items)) if items.is_empty() => parcel.write_int32(0),
            Value::SparseIntArray(Some(entries)) => {
                parcel.write_int32(
                    i32::try_from(entries.len()).map_err(|_| bad("sparse array too large"))?,
                );
                for (key, ints) in entries {
                    parcel.write_int32(*key);
                    parcel.write_int32(18);
                    parcel.write_int32(
                        i32::try_from(ints.len()).map_err(|_| bad("int array too large"))?,
                    );
                    for item in ints {
                        parcel.write_int32(*item);
                    }
                }
            }
            _ => return Err(unsupported("android.util.SparseArray")),
        },
        FieldOp::Bundle => write_bundle(parcel, expect_bundle(value)?)?,
        FieldOp::Fd => write_fd(parcel, value)?,
        FieldOp::Binder => parcel.write_strong_binder_opt(value.as_binder()),
        FieldOp::TypedArray(_class) => match value {
            Value::List(None) | Value::Skipped => parcel.write_int32(-1),
            Value::List(Some(items)) => {
                parcel.write_int32(
                    i32::try_from(items.len()).map_err(|_| bad("typed array too large"))?,
                );
                for item in items {
                    match expect_parcelable(item)? {
                        Parcelable::Null => parcel.write_int32(0),
                        p => {
                            parcel.write_int32(1);
                            write_payload(parcel, p)?;
                        }
                    }
                }
            }
            _ => return Err(bad(format!("expected typed array, got {value:?}"))),
        },
        FieldOp::Nested(class) => {
            let _ = class;
            write_payload(parcel, expect_parcelable(value)?)?;
        }
        FieldOp::ParcelableList(_class) => match value {
            Value::List(None) | Value::Skipped => parcel.write_int32(-1),
            Value::List(Some(items)) => {
                parcel.write_int32(
                    i32::try_from(items.len()).map_err(|_| bad("parcelable list too large"))?,
                );
                for item in items {
                    let p = expect_parcelable(item)?;
                    match p {
                        Parcelable::Null => parcel.write_string16_opt(None)?,
                        Parcelable::Ordered { class, .. } => {
                            let _ = class;
                            parcel.write_string16(class)?;
                            write_payload(parcel, p)?;
                        }
                        Parcelable::Fd(_) | Parcelable::Opaque { .. } => {
                            return Err(bad("parcelable list element is an fd or opaque"));
                        }
                    }
                }
            }
            _ => return Err(bad(format!("expected parcelable list, got {value:?}"))),
        },
        FieldOp::OptParcelableList(_class) => match value {
            Value::List(None) | Value::Skipped => parcel.write_int32(-1),
            Value::List(Some(items)) => {
                let n =
                    i32::try_from(items.len()).map_err(|_| bad("parcelable list too large"))?;
                parcel.write_int32(n);
                parcel.write_int32(n);
                for item in items {
                    let p = expect_parcelable(item)?;
                    match p {
                        Parcelable::Null => parcel.write_string16_opt(None)?,
                        Parcelable::Ordered { class, .. } => {
                            let _ = class;
                            parcel.write_string16(class)?;
                            write_payload(parcel, p)?;
                        }
                        Parcelable::Fd(_) | Parcelable::Opaque { .. } => {
                            return Err(bad("parcelable list element is an fd or opaque"));
                        }
                    }
                }
            }
            _ => return Err(bad(format!("expected parcelable list, got {value:?}"))),
        },
        FieldOp::Dynamic => write_dynamic(parcel, expect_dynamic(value)?)?,
        FieldOp::ComponentUnion => {
            let Value::Cond { present, values } = value else {
                return Err(bad(format!("expected a component union, got {value:?}")));
            };
            if !*present {
                parcel.write_int32(0);
                return Ok(());
            }
            let [component] = values.as_slice() else {
                return Err(bad("a component union carries exactly one component"));
            };
            let payload = expect_parcelable(component)?;
            let marker = match payload.class() {
                Some("android.content.pm.ActivityInfo") => 1,
                Some("android.content.pm.ServiceInfo") => 2,
                Some("android.content.pm.ProviderInfo") => 3,
                other => {
                    return Err(bad(format!(
                        "ResolveInfo cannot carry component class {other:?}"
                    )))
                }
            };
            parcel.write_int32(marker);
            write_payload(parcel, payload)?;
        }
        FieldOp::BoolCond(fields) => {
            let Value::Cond { present, values } = value else {
                return Err(bad(format!("expected boolean conditional, got {value:?}")));
            };
            parcel.write_bool(*present);
            if *present {
                if values.len() != fields.len() {
                    return Err(bad(format!(
                        "boolean conditional expects {} fields, got {}",
                        fields.len(),
                        values.len()
                    )));
                }
                for (field, value) in fields.iter().zip(values) {
                    write_field(*field, parcel, value)?;
                }
            }
            return Ok(());
        }
        FieldOp::ByteCond(fields) => {
            let Value::Cond { present, values } = value else {
                return Err(bad(format!("expected byte conditional, got {value:?}")));
            };
            parcel.write_byte(i8::from(*present));
            if *present {
                if values.len() != fields.len() {
                    return Err(bad(format!(
                        "byte conditional expects {} fields, got {}",
                        fields.len(),
                        values.len()
                    )));
                }
                for (field, value) in fields.iter().zip(values) {
                    write_field(*field, parcel, value)?;
                }
            }
            return Ok(());
        }
        FieldOp::SizedBlob => {
            let bytes = expect_byte_array(value)?.ok_or_else(|| bad("sized blob is null"))?;
            let size = i32::try_from(bytes.len()).map_err(|_| bad("sized blob too large"))?;
            parcel.write_int32(size);
            parcel.write_raw_bytes(&bytes);
        }
        FieldOp::Cond(fields) => {
            let Value::Cond { present, values } = value else {
                return Err(bad(format!("expected conditional, got {value:?}")));
            };
            parcel.write_int32(i32::from(*present));
            if *present {
                if values.len() != fields.len() {
                    return Err(bad(format!(
                        "conditional expects {} fields, got {}",
                        fields.len(),
                        values.len()
                    )));
                }
                for (field, value) in fields.iter().zip(values) {
                    write_field(*field, parcel, value)?;
                }
            }
        }
        FieldOp::BoolCond(fields) => {
            let Value::Cond { present, values } = value else {
                return Err(bad(format!("expected boolean conditional, got {value:?}")));
            };
            parcel.write_bool(*present);
            if *present {
                if values.len() != fields.len() {
                    return Err(bad(format!(
                        "boolean conditional expects {} fields, got {}",
                        fields.len(),
                        values.len()
                    )));
                }
                for (field, value) in fields.iter().zip(values) {
                    write_field(*field, parcel, value)?;
                }
            }
        }
        FieldOp::PersistableBundle => write_bundle(parcel, expect_bundle(value)?)?,
        FieldOp::TypedList(class) => match value {
            Value::List(None) | Value::Skipped => parcel.write_int32(-1),
            Value::List(Some(items)) => {
                parcel.write_int32(
                    i32::try_from(items.len()).map_err(|_| bad("typed list too large"))?,
                );
                for item in items {
                    let p = expect_parcelable(item)?;
                    match p {
                        Parcelable::Null => parcel.write_int32(0),
                        Parcelable::Ordered { .. } => {
                            parcel.write_int32(1);
                            let _ = class;
                            write_payload(parcel, p)?;
                        }
                        Parcelable::Fd(_) | Parcelable::Opaque { .. } => {
                            return Err(bad("typed list element is an fd or opaque"));
                        }
                    }
                }
            }
            _ => return Err(bad(format!("expected typed list, got {value:?}"))),
        },
        FieldOp::Interface => parcel.write_strong_binder_opt(value.as_binder()),
        FieldOp::CountedTyped(_class) => match value {
            Value::List(None) | Value::Skipped => parcel.write_int32(-1),
            Value::List(Some(items)) => {
                parcel.write_int32(
                    i32::try_from(items.len()).map_err(|_| bad("counted typed list too large"))?,
                );
                for item in items {
                    let p = expect_parcelable(item)?;
                    match p {
                        Parcelable::Null => parcel.write_int32(0),
                        Parcelable::Ordered { .. } => {
                            parcel.write_int32(1);
                            write_payload(parcel, p)?;
                        }
                        Parcelable::Fd(_) | Parcelable::Opaque { .. } => {
                            return Err(bad("counted typed element is an fd or opaque"));
                        }
                    }
                }
            }
            _ => return Err(bad(format!("expected counted typed list, got {value:?}"))),
        },
        FieldOp::Unsupported(class) => return Err(unsupported(class)),
        FieldOp::StaticComponentName => match value {
            Value::Parcelable(Parcelable::Null) | Value::Skipped => parcel.write_string16_opt(None)?,
            other => {
                let component = expect_parcelable(other)?;
                let fields = component
                    .fields()
                    .ok_or_else(|| bad("expected a ComponentName with fields"))?;
                let package = fields.first().ok_or_else(|| bad("ComponentName package"))?;
                let class = fields.get(1).ok_or_else(|| bad("ComponentName class"))?;
                parcel.write_string16_opt(expect_str(package)?)?;
                parcel.write_string16_opt(expect_str(class)?)?;
            }
        },
        FieldOp::Icon => {
            let payload = expect_parcelable(value)?;
            write_icon(parcel, payload)?;
        }
        FieldOp::ArraySet => match value {
            Value::List(None) | Value::Skipped => parcel.write_int32(-1),
            Value::List(Some(items)) => {
                parcel.write_int32(
                    i32::try_from(items.len()).map_err(|_| bad("ArraySet too large"))?,
                );
                for item in items {
                    let dynamic = match item {
                        Value::Parcelable(p) => {
                            crate::value::DynamicValue::Parcelable(p.clone())
                        }
                        Value::Str(s) => crate::value::DynamicValue::String(s.clone()),
                        Value::Skipped => crate::value::DynamicValue::Null,
                        other => {
                            return Err(bad(format!(
                                "expected an ArraySet element, got {other:?}"
                            )))
                        }
                    };
                    write_dynamic(parcel, &dynamic)?;
                }
            }
            _ => return Err(bad(format!("expected an ArraySet value, got {value:?}"))),
        },
        FieldOp::Cutout => write_cutout(parcel, value)?,
        FieldOp::CountedNested(_class) => match value {
            Value::List(None) | Value::Skipped => parcel.write_int32(-1),
            Value::List(Some(items)) => {
                parcel.write_int32(
                    i32::try_from(items.len()).map_err(|_| bad("counted payloads too large"))?,
                );
                for item in items {
                    write_payload(parcel, expect_parcelable(item)?)?;
                }
            }
            _ => return Err(bad(format!("expected counted payloads, got {value:?}"))),
        },
        FieldOp::Counted(inner) => match value {
            Value::List(None) | Value::Skipped => parcel.write_int32(-1),
            Value::List(Some(items)) => {
                parcel.write_int32(
                    i32::try_from(items.len()).map_err(|_| bad("counted list too large"))?,
                );
                for item in items {
                    let Value::Cond { present, values } = item else {
                        return Err(bad(format!("expected counted element, got {item:?}")));
                    };
                    if !*present || values.len() != inner.len() {
                        return Err(bad(format!(
                            "counted element expects {} fields, got {values:?}",
                            inner.len()
                        )));
                    }
                    for (f, v) in inner.iter().zip(values) {
                        write_field(*f, parcel, v)?;
                    }
                }
            }
            _ => return Err(bad(format!("expected counted list, got {value:?}"))),
        },
        FieldOp::ValueList => match value {
            Value::List(None) | Value::Skipped => parcel.write_int32(-1),
            Value::List(Some(items)) => {
                parcel.write_int32(
                    i32::try_from(items.len()).map_err(|_| bad("value list too large"))?,
                );
                for item in items {
                    let Value::Dynamic(d) = item else {
                        return Err(bad(format!("expected list value, got {item:?}")));
                    };
                    write_dynamic(parcel, d)?;
                }
            }
            _ => return Err(bad(format!("expected value list, got {value:?}"))),
        },
        FieldOp::Named(_) | FieldOp::IgnoredNamed(_) => {
            let p = expect_parcelable(value)?;
            match p {
                Parcelable::Null => parcel.write_string16_opt(None)?,
                Parcelable::Ordered { class, .. } => {
                    parcel.write_string16(class)?;
                    write_payload(parcel, p)?;
                }
                Parcelable::Fd(_) | Parcelable::Opaque { .. } => {
                    return Err(bad("named parcelable is an fd or opaque"));
                }
            }
        }
        FieldOp::Typed(class) | FieldOp::IgnoredTyped(class) => {
            let p = expect_parcelable(value)?;
            match p {
                Parcelable::Null => parcel.write_int32(0),
                Parcelable::Ordered { .. } => {
                    parcel.write_int32(1);
                    if class == "android.os.IBinder" {
                        let id = p
                            .field(0)
                            .and_then(Value::as_int)
                            .and_then(|v| u64::try_from(v).ok())
                            .map(raydo_parcel::BinderId);
                        parcel.write_strong_binder_opt(id);
                    } else {
                        write_payload(parcel, p)?;
                    }
                }
                Parcelable::Fd(_) | Parcelable::Opaque { .. } => {
                    return Err(bad("typed parcelable is an fd or opaque"));
                }
            }
        }
    }
    Ok(())
}

fn bad(detail: impl Into<String>) -> ServiceError {
    ServiceError::BadReply {
        interface: "parcelable".into(),
        method: "field".into(),
        detail: detail.into(),
    }
}

fn expect_int(v: &Value) -> Result<i32> {
    v.as_int()
        .ok_or_else(|| bad(format!("expected int, got {v:?}")))
}
fn expect_long(v: &Value) -> Result<i64> {
    v.as_long()
        .ok_or_else(|| bad(format!("expected long, got {v:?}")))
}
fn expect_float(v: &Value) -> Result<f32> {
    v.as_float()
        .ok_or_else(|| bad(format!("expected float, got {v:?}")))
}
fn expect_double(v: &Value) -> Result<f64> {
    match v {
        Value::Double(d) => Ok(*d),
        _ => Err(bad(format!("expected double, got {v:?}"))),
    }
}
fn expect_bool(v: &Value) -> Result<bool> {
    v.as_bool()
        .ok_or_else(|| bad(format!("expected bool, got {v:?}")))
}
fn expect_byte(v: &Value) -> Result<i8> {
    match v {
        Value::Byte(b) => Ok(*b),
        _ => Err(bad(format!("expected byte, got {v:?}"))),
    }
}
fn expect_char(v: &Value) -> Result<u16> {
    match v {
        Value::Char(c) => Ok(*c),
        _ => Err(bad(format!("expected char, got {v:?}"))),
    }
}
fn expect_str(v: &Value) -> Result<Option<&str>> {
    match v {
        Value::Str(s) | Value::Str8(s) => Ok(s.as_deref()),
        _ => Err(bad(format!("expected string, got {v:?}"))),
    }
}
fn expect_string_array(v: &Value) -> Result<Option<&Vec<Option<String>>>> {
    match v {
        Value::StringArray(a) => Ok(a.as_ref()),
        _ => Err(bad(format!("expected string array, got {v:?}"))),
    }
}
fn expect_string_list(v: &Value) -> Result<Option<&Vec<Option<String>>>> {
    match v {
        Value::StringList(a) => Ok(a.as_ref()),
        _ => Err(bad(format!("expected string list, got {v:?}"))),
    }
}
fn expect_int_array(v: &Value) -> Result<Option<&[i32]>> {
    match v {
        Value::IntArray(a) => Ok(a.as_deref()),
        _ => Err(bad(format!("expected int array, got {v:?}"))),
    }
}
fn expect_long_array(v: &Value) -> Result<Option<&[i64]>> {
    match v {
        Value::LongArray(a) => Ok(a.as_deref()),
        _ => Err(bad(format!("expected long array, got {v:?}"))),
    }
}
fn expect_float_array(v: &Value) -> Result<Option<&[f32]>> {
    match v {
        Value::FloatArray(a) => Ok(a.as_deref()),
        _ => Err(bad(format!("expected float array, got {v:?}"))),
    }
}
fn expect_byte_array(v: &Value) -> Result<Option<&[u8]>> {
    match v {
        Value::ByteArray(a) => Ok(a.as_deref()),
        _ => Err(bad(format!("expected byte array, got {v:?}"))),
    }
}
fn expect_bundle(v: &Value) -> Result<Option<&Bundle>> {
    match v {
        Value::Bundle(b) => Ok(b.as_ref()),
        _ => Err(bad(format!("expected bundle, got {v:?}"))),
    }
}
fn expect_dynamic(v: &Value) -> Result<&crate::value::DynamicValue> {
    match v {
        Value::Dynamic(d) => Ok(d),
        _ => Err(bad(format!("expected dynamic value, got {v:?}"))),
    }
}
fn expect_parcelable(v: &Value) -> Result<&Parcelable> {
    v.as_parcelable()
        .ok_or_else(|| bad(format!("expected parcelable, got {v:?}")))
}

// ---------------------------------------------------------------------------
// Bundle (scalar/string subset)
// ---------------------------------------------------------------------------

/// `Parcel.VAL_*` tags used by the subset Raydo models.
pub mod val {
    /// `VAL_NULL`.
    pub const NULL: i32 = -1;
    /// `VAL_STRING`.
    pub const STRING: i32 = 0;
    /// `VAL_INTEGER`.
    pub const INTEGER: i32 = 1;
    /// `VAL_SHORT` (`Bundle.putShort`): the tag, then a 4-byte int
    /// (`Parcel.writeValue` VAL_SHORT → `writeInt`).
    pub const SHORT: i32 = 5;
    /// `VAL_LONG`.
    pub const LONG: i32 = 6;
    /// `VAL_FLOAT`.
    pub const FLOAT: i32 = 7;
    /// `VAL_DOUBLE`.
    pub const DOUBLE: i32 = 8;
    /// `VAL_BOOLEAN`.
    pub const BOOLEAN: i32 = 9;
    /// `VAL_BYTE`.
    pub const BYTE: i32 = 20;
    /// `VAL_BYTEARRAY`.
    pub const BYTEARRAY: i32 = 13;
    /// `VAL_INTARRAY`.
    pub const INTARRAY: i32 = 18;
    /// `VAL_STRINGARRAY`.
    pub const STRINGARRAY: i32 = 14;
    /// `VAL_MAP`.
    pub const MAP: i32 = 2;
    /// `VAL_BUNDLE`.
    pub const BUNDLE: i32 = 3;
    /// `VAL_IBINDER`.
    pub const IBINDER: i32 = 15;
    /// `VAL_PARCELABLE`.
    pub const PARCELABLE: i32 = 4;
    /// `VAL_CHARSEQUENCE` (`Bundle.putCharSequence`, `MediaMetadata.Builder.putText`):
    /// `TextUtils.writeToParcel` — an `int` kind (`1` plain, `0` zero-span Spanned),
    /// a `String8`, and for kind 0 the span-list terminator `0`.
    pub const CHARSEQUENCE: i32 = 10;

    /// `VAL_OBJECTARRAY` (`Parcel.writeArray(Object[])`).
    pub const OBJECTARRAY: i32 = 17;
    /// `VAL_LIST` (`Parcel.writeList`).
    pub const LIST: i32 = 11;
    /// `VAL_PARCELABLEARRAY` (`Parcel.writeParcelableArray`).
    pub const PARCELABLEARRAY: i32 = 16;
    /// `VAL_LONGARRAY`.
    pub const LONGARRAY: i32 = 19;
    /// `VAL_SERIALIZABLE` (`Parcel.writeSerializable`).
    pub const SERIALIZABLE: i32 = 21;
    /// `VAL_BOOLEANARRAY`: one `int` per element.
    pub const BOOLEANARRAY: i32 = 23;
    /// `VAL_CHARSEQUENCEARRAY`: one `TextUtils.writeToParcel` per element.
    pub const CHARSEQUENCEARRAY: i32 = 24;
    /// `VAL_PERSISTABLEBUNDLE`: `BaseBundle`'s own length and magic.
    pub const PERSISTABLEBUNDLE: i32 = 25;
    /// `VAL_SIZE`: two `int`s.
    pub const SIZE: i32 = 26;
    /// `VAL_SIZEF`: two `float`s.
    pub const SIZEF: i32 = 27;
    /// `VAL_DOUBLEARRAY`.
    pub const DOUBLEARRAY: i32 = 28;
    /// `VAL_CHAR`: one `int`.
    pub const CHAR: i32 = 29;
    /// `VAL_SHORTARRAY`: one `int` per element.
    pub const SHORTARRAY: i32 = 30;
    /// `VAL_CHARARRAY`: one `int` per element.
    pub const CHARARRAY: i32 = 31;
    /// `VAL_FLOATARRAY`.
    pub const FLOATARRAY: i32 = 32;

    /// `VAL_SPARSEARRAY` (`writeValue` of a `SparseArray`).
    ///
    /// The image's build numbers this tag **12**, like the
    /// `android-14.0.0_r75` source (`VAL_LIST` is 11 there; MPROC7's brief
    /// called 12 "VAL_LIST", but the guest's `activityStopped` bundle shows the
    /// sparse-array body: after the size the first word is an `int` key —
    /// measured `0x1020012`, `android:id/content` — which is not a `writeValue`
    /// type tag). The length word still validates the decode, so a body read
    /// with the wrong shape fails structurally instead of desynchronising.
    pub const SPARSEARRAY: i32 = 12;
}

/// Read a `writeBundle` payload.
///
/// Android's `BaseBundle.writeToParcelInner` writes a 4-byte-aligned byte
/// length, then the `ArrayMap` size and entries (`Bundle.readBundle` checks the
/// alignment). Raydo models exactly that layout so the real framework reads it.
pub fn read_bundle(parcel: &mut Parcel) -> Result<Option<Bundle>> {
    let length = parcel.read_int32()?;
    if length < 0 {
        return Ok(None);
    }
    // `BaseBundle.writeToParcelInner`'s "special case for empty bundles":
    // a bundle with no entries writes a single `0` length and no magic/payload
    // (the framework's own `EMPTY_PARCEL` fast path writes the same `0`). It is
    // an **empty bundle**, not null. K3c hit this: every `ProviderInfo` the
    // framework writes in `publishContentProviders` carries an empty `metaData`.
    if length == 0 {
        return Ok(Some(Bundle::new()));
    }
    // Android 14 `BaseBundle` writes a `BUNDLE_MAGIC` header after the length.
    let magic = parcel.read_int32()?;
    if magic as u32 != BUNDLE_MAGIC {
        return Err(ServiceError::BadRequest {
            interface: "bundle".into(),
            method: "readBundle".into(),
            detail: format!("bad Bundle magic {magic:#x}"),
        });
    }
    let size = parcel.read_int32()?;
    if size < 0 {
        return Ok(None);
    }
    let mut bundle = Bundle::new();
    for _ in 0..size {
        let key = match parcel.read_string16()? {
            Some(k) => k,
            None => continue,
        };
        let value = read_dynamic(parcel)?;
        bundle.put(key, dynamic_to_value(value));
    }
    Ok(Some(bundle))
}

/// The Android 14 `BaseBundle` magic header (`"BNDL"`).
// ---------------------------------------------------------------------------
// android.content.Intent (W35)
// ---------------------------------------------------------------------------

/// The codec key for `android.content.Intent`.
pub const INTENT_CLASS: &str = "android.content.Intent";
pub const PARCELABLE_IBINDER_CLASS: &str = "androidx.test.internal.util.ParcelableIBinder";
/// CTS `com.android.compatibility.common.util.IBinderParcelable`: a one-field
/// wrapper around `writeStrongBinder`, used in `ServiceTest` Intents.
pub const IBINDER_PARCELABLE_CLASS: &str =
    "com.android.compatibility.common.util.IBinderParcelable";
pub const SIZE_CONFIGURATION_BUCKETS_CLASS: &str = "android.window.SizeConfigurationBuckets";

/// `ParceledListSlice<T>` has a variable payload (count, element class name,
/// then each element's `writeTypedObject` presence marker + payload) that no
/// flat [`ParcelableSpec`] models. It is decoded into one
/// `Value::List(Some([Value::Parcelable(..)]))` field.
pub const PARCELED_LIST_SLICE: &str = "android.content.pm.ParceledListSlice";

/// The elements of a decoded [`PARCELED_LIST_SLICE`] payload.
#[must_use]
pub fn parceled_list_items(value: &Parcelable) -> Option<&[Value]> {
    let Parcelable::Ordered { class, values } = value else {
        return None;
    };
    if class != PARCELED_LIST_SLICE {
        return None;
    }
    match values.first() {
        Some(Value::List(Some(items))) => Some(items),
        _ => None,
    }
}

/// Build a [`PARCELED_LIST_SLICE`] payload from already-decoded elements.
#[must_use]
pub fn parceled_list_of(items: Vec<Value>) -> Parcelable {
    Parcelable::Ordered {
        class: PARCELED_LIST_SLICE.to_string(),
        values: vec![Value::List(Some(items))],
    }
}

fn read_parceled_list_slice(parcel: &mut Parcel) -> Result<Parcelable> {
    let n = parcel.read_int32()?;
    let mut items = Vec::new();
    if n > 0 {
        let element_class = parcel
            .read_string16()?
            .ok_or_else(|| ServiceError::BadRequest {
                interface: PARCELED_LIST_SLICE.into(),
                method: "read".into(),
                detail: "a non-empty ParceledListSlice has no element class name".into(),
            })?;
        let n = n as usize;
        if n > parcel.remaining() {
            return Err(ParcelError::BadLength {
                len: n,
                max: parcel.remaining(),
            }
            .into());
        }
        for _ in 0..n {
            if parcel.read_int32()? == 0 {
                // The rest of the list is fetched from a binder retriever. Raydo
                // only models the inline case; a real device would transact on
                // the retriever, which is not needed for the small channel
                // lists real apps create on install.
                return Err(ServiceError::UnsupportedParcelable {
                    class: format!("{PARCELED_LIST_SLICE} (remote retriever)"),
                });
            }
            items.push(Value::Parcelable(read_payload(&element_class, parcel)?));
        }
    }
    Ok(parceled_list_of(items))
}

fn write_parceled_list_slice(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    let items = parceled_list_items(value).ok_or_else(|| bad("malformed ParceledListSlice"))?;
    parcel.write_int32(i32::try_from(items.len()).map_err(|_| bad("list too large"))?);
    if items.is_empty() {
        return Ok(());
    }
    let first = items[0]
        .as_parcelable()
        .ok_or_else(|| bad("ParceledListSlice element is not a parcelable"))?;
    let class = first
        .class()
        .ok_or_else(|| bad("ParceledListSlice cannot carry a null first element"))?;
    parcel.write_string16(class)?;
    for item in items {
        let p = expect_parcelable(item)?;
        match p {
            Parcelable::Null => parcel.write_int32(0),
            Parcelable::Ordered { .. } => {
                parcel.write_int32(1);
                write_payload(parcel, p)?;
            }
            Parcelable::Fd(_) | Parcelable::Opaque { .. } => {
                return Err(bad("ParceledListSlice element is an fd or opaque"));
            }
        }
    }
    Ok(())
}
/// `android.content.ComponentName` (the *typed-object* shape: two String16s).
const COMPONENT_CLASS: &str = "android.content.ComponentName";
/// `android.graphics.Rect` (four ints, used for `Intent.mSourceBounds`).
const RECT_CLASS: &str = "android.graphics.Rect";
/// `android.net.Uri`.
///
/// The image's format (its own framework dex, MPROC6/LAUNCHEXTRAS evidence):
/// the **static** `Uri.writeToParcel(Parcel, Uri)` writes `writeInt(0)` for a
/// null Uri and otherwise calls the concrete `Uri.writeToParcel(Parcel, int)`,
/// which writes its type tag and `writeString8(toString())`:
///
/// | tag | class | body |
/// |---|---|---|
/// | 0 | null | — |
/// | 1 | `StringUri` | `writeString8(uriString)` |
/// | 2 | `OpaqueUri` | `writeString8(toString())` |
/// | 3 | `HierarchicalUri` | `writeString8(toString())` |
///
/// `Uri.parse(String)` on this image always constructs a `StringUri`
/// (`Uri.parse` -> `new Uri$StringUri`), so a data URI a caller supplies is
/// written as tag 1 + String8. `Uri.readFrom`/`Uri$1.createFromParcel` reads
/// exactly that shape back, so the guest's real `Intent` sees the same Uri.
/// `Uri.CREATOR` type tag: null.
const URI_TYPE_NULL: i32 = 0;
/// `Uri.CREATOR` type tag: `Uri$StringUri` (what `Uri.parse` always builds).
const URI_TYPE_STRING: i32 = 1;
/// `Uri.CREATOR` type tag: `Uri$OpaqueUri` (`fromParts`).
const URI_TYPE_OPAQUE: i32 = 2;
/// `Uri.CREATOR` type tag: `Uri$HierarchicalUri` (`Builder.build`).
const URI_TYPE_HIERARCHICAL: i32 = 3;
/// `android.content.ClipData` (shape reader for the clipboard path).
const CLIP_DATA_CLASS: &str = "android.content.ClipData";

/// Field indices in the [`Parcelable::Ordered`] value [`read_intent`] returns
/// and [`write_intent`] consumes, in `Intent.writeToParcel` order.
pub const INTENT_ACTION: usize = 0;
/// `mData` (`Value::Str(Some(uri))`; `None` = a null `Uri`).
pub const INTENT_DATA: usize = 1;
/// `mType`.
pub const INTENT_TYPE: usize = 2;
/// `mIdentifier`.
pub const INTENT_IDENTIFIER: usize = 3;
/// `mFlags`.
pub const INTENT_FLAGS: usize = 4;
/// `mPackage`.
pub const INTENT_PACKAGE: usize = 5;
/// `mComponent` (a `ComponentName` parcelable, or `Null`).
pub const INTENT_COMPONENT: usize = 6;
/// `mSourceBounds` (a `Rect` parcelable, or `Null`).
pub const INTENT_SOURCE_BOUNDS: usize = 7;
/// `mCategories` (`StringList`).
pub const INTENT_CATEGORIES: usize = 8;
/// `mSelector` (a nested `Intent`, or `Null`).
pub const INTENT_SELECTOR: usize = 9;
/// `mClipData` (a `ClipData` parcelable, or `Null`).
pub const INTENT_CLIP_DATA: usize = 10;
/// `mContentUserHint`.
pub const INTENT_CONTENT_USER_HINT: usize = 11;
/// `mExtras` (`Bundle`).
pub const INTENT_EXTRAS: usize = 12;
/// `mOriginalIntent` (a nested `Intent`, or `Null`).
pub const INTENT_ORIGINAL: usize = 13;
/// Number of fields the codec produces.
pub const INTENT_FIELDS: usize = 14;

/// Deepest `selector`/`originalIntent` nesting accepted. A real Intent nests at
/// most two; the cap keeps a hostile parcel from recursing without bound.
pub const MAX_INTENT_DEPTH: usize = 4;
/// Largest accepted `mCategories` count.
pub const MAX_INTENT_CATEGORIES: i32 = 1024;

/// Write an `android.content.Intent` payload (no `writeTypedObject` marker).
///
/// The order is the image's `Landroid/content/Intent;->writeToParcel` sequence
/// (W32 §3), and the two wire traps are honoured:
///
/// * every Intent-level string is **String8** (`writeString8`);
/// * `ComponentName` here is the *static* writer, so a null component is a
///   **single null String16** (no presence word) and a present one is two
///   String16s — not the typed-object shape.
pub fn write_intent(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    let Parcelable::Ordered { class, values } = value else {
        return Err(unsupported(INTENT_CLASS));
    };
    if class != INTENT_CLASS || values.len() != INTENT_FIELDS {
        return Err(ServiceError::BadReply {
            interface: "parcelable".into(),
            method: INTENT_CLASS.into(),
            detail: format!("expected {INTENT_FIELDS} fields, got {}", values.len()),
        });
    }
    parcel.write_string8_opt(expect_str(&values[INTENT_ACTION])?)?;
    match expect_str(&values[INTENT_DATA])? {
        // A null `Uri` is `writeInt(0)`; a non-null one is a `StringUri` (the
        // image's `Uri.parse` always builds one): tag 1 + `writeString8`.
        Some(uri) => {
            parcel.write_int32(URI_TYPE_STRING);
            parcel.write_string8(uri)?;
        }
        None => parcel.write_int32(0),
    }
    parcel.write_string8_opt(expect_str(&values[INTENT_TYPE])?)?;
    parcel.write_string8_opt(expect_str(&values[INTENT_IDENTIFIER])?)?;
    parcel.write_int32(expect_int(&values[INTENT_FLAGS])?);
    parcel.write_string8_opt(expect_str(&values[INTENT_PACKAGE])?)?;
    match expect_parcelable(&values[INTENT_COMPONENT])? {
        Parcelable::Null => parcel.write_string16_opt(None)?,
        Parcelable::Ordered { values, .. } if values.len() == 2 => {
            parcel.write_string16_opt(expect_str(&values[0])?)?;
            parcel.write_string16_opt(expect_str(&values[1])?)?;
        }
        other => {
            return Err(ServiceError::BadReply {
                interface: "parcelable".into(),
                method: INTENT_CLASS.into(),
                detail: format!("component must be two String16s, got {other:?}"),
            })
        }
    };
    match expect_parcelable(&values[INTENT_SOURCE_BOUNDS])? {
        Parcelable::Null => parcel.write_int32(0),
        Parcelable::Ordered { values, .. } if values.len() == 4 => {
            parcel.write_int32(1);
            for v in values {
                parcel.write_int32(expect_int(v)?);
            }
        }
        other => {
            return Err(ServiceError::BadReply {
                interface: "parcelable".into(),
                method: INTENT_CLASS.into(),
                detail: format!("sourceBounds must be four ints, got {other:?}"),
            })
        }
    }
    match &values[INTENT_CATEGORIES] {
        Value::StringList(None) | Value::StringArray(None) => parcel.write_int32(0),
        Value::StringList(Some(items)) | Value::StringArray(Some(items)) => {
            parcel.write_int32(i32::try_from(items.len()).unwrap_or(i32::MAX));
            for item in items {
                parcel.write_string8_opt(item.as_deref())?;
            }
        }
        other => {
            return Err(ServiceError::BadReply {
                interface: "parcelable".into(),
                method: INTENT_CLASS.into(),
                detail: format!("categories must be a String list, got {other:?}"),
            })
        }
    }
    write_nested_intent(parcel, &values[INTENT_SELECTOR])?;
    match expect_parcelable(&values[INTENT_CLIP_DATA])? {
        Parcelable::Null => parcel.write_int32(0),
        clip => {
            parcel.write_int32(1);
            write_clip_parcelable(parcel, clip)?;
        }
    }
    parcel.write_int32(expect_int(&values[INTENT_CONTENT_USER_HINT])?);
    write_bundle(parcel, expect_bundle(&values[INTENT_EXTRAS])?)?;
    write_nested_intent(parcel, &values[INTENT_ORIGINAL])
}

fn write_nested_intent(parcel: &mut Parcel, value: &Value) -> Result<()> {
    match expect_parcelable(value)? {
        Parcelable::Null => {
            parcel.write_int32(0);
            Ok(())
        }
        nested @ Parcelable::Ordered { .. } => {
            parcel.write_int32(1);
            write_intent(parcel, nested)
        }
        other => Err(ServiceError::BadReply {
            interface: "parcelable".into(),
            method: INTENT_CLASS.into(),
            detail: format!("nested intent must be an Intent or null, got {other:?}"),
        }),
    }
}

/// Read an `android.content.Intent` payload (no `writeTypedObject` marker).
pub fn read_intent(parcel: &mut Parcel) -> Result<Parcelable> {
    read_intent_at(parcel, 0)
}

fn read_intent_at(parcel: &mut Parcel, depth: usize) -> Result<Parcelable> {
    if depth > MAX_INTENT_DEPTH {
        return Err(ServiceError::BadRequest {
            interface: INTENT_CLASS.into(),
            method: "readFromParcel".into(),
            detail: format!("Intent nesting deeper than {MAX_INTENT_DEPTH}"),
        });
    }
    let action = parcel.read_string8()?;
    // `Uri`: `readInt` type, then `writeString8(toString())` for every non-null
    // type (1 StringUri, 2 OpaqueUri, 3 HierarchicalUri). A type this image
    // does not define is a structural error, never a guessed string read that
    // would misalign every field after it.
    let uri_type = parcel.read_int32()?;
    let data = match uri_type {
        URI_TYPE_NULL => None,
        URI_TYPE_STRING | URI_TYPE_OPAQUE | URI_TYPE_HIERARCHICAL => parcel.read_string8()?,
        other => {
            return Err(ServiceError::BadRequest {
                interface: INTENT_CLASS.into(),
                method: "readFromParcel".into(),
                detail: format!("unknown Uri type {other}"),
            })
        }
    };
    let type_ = parcel.read_string8()?;
    let identifier = parcel.read_string8()?;
    let flags = parcel.read_int32()?;
    let package = parcel.read_string8()?;
    // `ComponentName.writeToParcel(ComponentName, Parcel)` (static): a null
    // component is one null String16 — **no presence word**.
    let component = match parcel.read_string16()? {
        None => Value::Parcelable(Parcelable::Null),
        Some(package) => {
            let class = parcel.read_string16()?;
            Value::Parcelable(Parcelable::ordered(
                COMPONENT_CLASS,
                vec![Value::Str(Some(package)), Value::Str(class)],
            ))
        }
    };
    let source_bounds = if parcel.read_int32()? != 0 {
        let mut values = Vec::with_capacity(4);
        for _ in 0..4 {
            values.push(Value::Int(parcel.read_int32()?));
        }
        Value::Parcelable(Parcelable::ordered(RECT_CLASS, values))
    } else {
        Value::Parcelable(Parcelable::Null)
    };
    let count = parcel.read_int32()?;
    if count > MAX_INTENT_CATEGORIES {
        return Err(ServiceError::BadRequest {
            interface: INTENT_CLASS.into(),
            method: "readFromParcel".into(),
            detail: format!("category count {count} exceeds {MAX_INTENT_CATEGORIES}"),
        });
    }
    let categories = if count <= 0 {
        Value::StringList(None)
    } else {
        let mut items = Vec::with_capacity(count as usize);
        for _ in 0..count {
            items.push(parcel.read_string8()?);
        }
        Value::StringList(Some(items))
    };
    let selector = read_nested_intent(parcel, depth)?;
    // MPROC1: a `writeTypedObject` ClipData marker may legitimately be present.
    // `Instrumentation.execStartActivity` calls `Intent.migrateExtraStreamToClipData`,
    // so the framework itself puts a ClipData on any `ACTION_SEND` text/image
    // intent before the binder call — refusing it made every share unsupported.
    let clip_data = if parcel.read_int32()? != 0 {
        Value::Parcelable(read_clip_parcelable(parcel)?)
    } else {
        Value::Parcelable(Parcelable::Null)
    };
    let content_user_hint = parcel.read_int32()?;
    let extras = Value::Bundle(read_bundle(parcel)?);
    let original = read_nested_intent(parcel, depth)?;
    Ok(Parcelable::ordered(
        INTENT_CLASS,
        vec![
            Value::Str(action),
            Value::Str(data),
            Value::Str(type_),
            Value::Str(identifier),
            Value::Int(flags),
            Value::Str(package),
            component,
            source_bounds,
            categories,
            selector,
            clip_data,
            Value::Int(content_user_hint),
            extras,
            original,
        ],
    ))
}

/// Largest accepted `ClipData` item count (a bounded reader, never a guess).
pub const MAX_CLIP_ITEMS: i32 = 256;

/// Consume an `android.content.ClipData` payload (`writeToParcel` order, no
/// marker: the `writeTypedObject` presence word is read by the caller).
///
/// The wire is:
///
/// ```text
/// ClipDescription: CharSequence label, String16[] mimeTypes,
///                  PersistableBundle extras, long timeStamp,
///                  boolean isStyledText, int classificationStatus,
///                  Bundle confidences
/// int iconPresent   (1 = Bitmap follows — never produced for a text/URI clip)
/// int itemCount
///   per item: CharSequence text, String8 htmlText,
///             TypedObject Intent, TypedObject IntentSender,
///             TypedObject Uri, TypedObject ActivityInfo, TypedObject TextLinks
/// ```
///
/// Everything a share/pick actually produces is decoded; the two shapes Raydo
/// cannot decode (an icon `Bitmap`, a non-null `TextLinks`/`ActivityInfo`) are a
/// structured `UNSUPPORTED_PARCELABLE` instead of a misaligned parcel.
pub fn skip_clip_data(parcel: &mut Parcel) -> Result<()> {
    read_clip_data(parcel, false).map(|_| ())
}

/// What the clipboard needs to know about a `ClipData` it stores (the bytes are
/// kept verbatim; these are read from them, not guessed).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClipShape {
    /// `ClipDescription.getLabel()` (plain text only).
    pub label: String,
    /// The description's MIME types.
    pub mime_types: Vec<String>,
    /// Byte length of the inline `ClipDescription` at the start of the clip.
    pub description_len: usize,
    /// `ClipData.getItemCount()`.
    pub item_count: i32,
    /// The first item's text is non-empty.
    pub has_text: bool,
    /// The first item has a `Uri`.
    pub has_uri: bool,
    /// The first item has an `Intent`.
    pub has_intent: bool,
    /// The first item's text (`None` when it carries no text).
    pub text: Option<String>,
    /// The first item's HTML text (`None` when it carries no HTML).
    pub html: Option<String>,
    /// The first item's `Uri` string (`None` when it carries no `Uri`).
    pub uri: Option<String>,
    /// `ClipDescription.getTimestamp()` as read from the clip.
    pub timestamp: i64,
    /// `ClipDescription.isStyledText()` as read from the clip.
    pub is_styled: bool,
    /// `ClipDescription.getClassificationStatus()` as read from the clip.
    pub classification_status: i32,
    /// Byte offset of `mTimeStamp` from the start of the clip payload.
    pub timestamp_offset: usize,
    /// Byte offset of `mClassificationStatus` from the start of the clip payload.
    pub classification_offset: usize,
}

/// Write a one-item `android.content.ClipData` payload (`writeToParcel` order,
/// no `writeTypedObject` presence marker).
pub fn write_clip_data(
    parcel: &mut Parcel,
    label: Option<&str>,
    mime_type: &str,
    text: Option<&str>,
    html: Option<&str>,
    uri: Option<&str>,
) -> Result<()> {
    write_field(
        FieldOp::CharSequence,
        parcel,
        &Value::Str(label.map(str::to_string)),
    )?;
    parcel.write_int32(1);
    parcel.write_string16(mime_type)?;
    write_bundle(parcel, None)?;
    parcel.write_int64(0);
    parcel.write_bool(false);
    parcel.write_int32(1);
    write_bundle(parcel, Some(&crate::value::Bundle::new()))?;
    parcel.write_int32(0);
    parcel.write_int32(1);
    write_field(
        FieldOp::CharSequence,
        parcel,
        &Value::Str(text.map(str::to_string)),
    )?;
    parcel.write_string8_opt(html)?;
    parcel.write_int32(0);
    match uri {
        Some(uri) => {
            parcel.write_int32(1);
            parcel.write_int32(URI_TYPE_STRING);
            parcel.write_string8(uri)?;
        }
        None => parcel.write_int32(0),
    }
    parcel.write_int32(0);
    parcel.write_int32(0);
    Ok(())
}

/// [`skip_clip_data`] for the clipboard: the same reader, but an item that
/// carries a `Uri` or an `Intent` is accepted (a copied file/link clip), and the
/// clip's facts are returned. An icon `Bitmap`, an `ActivityInfo` or `TextLinks`
/// is still a structured `UNSUPPORTED_PARCELABLE`.
pub fn read_clip_shape(parcel: &mut Parcel) -> Result<ClipShape> {
    read_clip_data(parcel, true)
}

/// Rewrite a stored clip payload's inline `ClipDescription` timestamp and
/// classification status, as `ClipboardService.setPrimaryClipInternalNoClassifyLocked`
/// and `startClassificationLocked` do on the platform. Every other byte is
/// preserved, so the framework's `ClipDescription.CREATOR` reads the same
/// shape with the new fields.
pub fn stamp_clip_description(
    bytes: &mut [u8],
    shape: &ClipShape,
    timestamp: i64,
    classification_status: i32,
) -> Result<()> {
    let bad = |what: &str| ServiceError::BadReply {
        interface: CLIP_DATA_CLASS.into(),
        method: "writeToParcel".into(),
        detail: format!("stored clip {what} is outside the clip payload"),
    };
    let ts_end = shape.timestamp_offset.checked_add(8).ok_or_else(|| bad("timestamp"))?;
    if ts_end > bytes.len() || ts_end > shape.description_len {
        return Err(bad("timestamp"));
    }
    bytes[shape.timestamp_offset..ts_end].copy_from_slice(&timestamp.to_le_bytes());
    let class_end = shape
        .classification_offset
        .checked_add(4)
        .ok_or_else(|| bad("classification status"))?;
    if class_end > bytes.len() || class_end > shape.description_len {
        return Err(bad("classification status"));
    }
    bytes[shape.classification_offset..class_end]
        .copy_from_slice(&classification_status.to_le_bytes());
    Ok(())
}

fn read_clip_data(parcel: &mut Parcel, allow_payloads: bool) -> Result<ClipShape> {
    // The shape is part of the structured error: "which ClipData field is not
    // modelled" is what tells a caller whether their share can be captured.
    let unsupported_shape = |what: &str| ServiceError::UnsupportedParcelable {
        class: format!("{CLIP_DATA_CLASS} ({what})"),
    };
    let start = parcel.data_position();
    let mut shape = ClipShape::default();
    // ClipDescription.writeToParcel: written inline (a direct call, no marker).
    let label = read_field(FieldOp::CharSequence, parcel)?;
    if let Value::Str(Some(label)) = label {
        shape.label = label;
    }
    let mime_count = parcel.read_int32()?;
    if mime_count < 0 {
        return Err(unsupported_shape("null mimeTypes"));
    }
    if mime_count > MAX_CLIP_ITEMS {
        return Err(ServiceError::BadRequest {
            interface: INTENT_CLASS.into(),
            method: "readFromParcel".into(),
            detail: format!("ClipData mime type count {mime_count} exceeds {MAX_CLIP_ITEMS}"),
        });
    }
    for _ in 0..mime_count {
        if let Some(mime) = parcel.read_string16()? {
            shape.mime_types.push(mime);
        }
    }
    // `PersistableBundle mExtras`: the `writeBundle` shape (`-1` null, `0` the
    // framework's empty fast path, else `[length][magic][count][entries]`).
    let _ = read_bundle(parcel)?;
    shape.timestamp_offset = parcel.data_position() - start;
    shape.timestamp = parcel.read_int64()?;
    shape.is_styled = parcel.read_bool()?;
    shape.classification_offset = parcel.data_position() - start;
    shape.classification_status = parcel.read_int32()?;
    // `confidencesToBundle()`: a real Bundle (`writeBundle` shape).
    let _ = read_bundle(parcel)?;
    shape.description_len = parcel.data_position() - start;
    if parcel.read_int32()? != 0 {
        return Err(unsupported_shape("icon (a Bitmap payload)"));
    }
    let items = parcel.read_int32()?;
    if items < 0 {
        return Err(unsupported_shape("null item list"));
    }
    if items > MAX_CLIP_ITEMS {
        return Err(ServiceError::BadRequest {
            interface: INTENT_CLASS.into(),
            method: "readFromParcel".into(),
            detail: format!("ClipData item count {items} exceeds {MAX_CLIP_ITEMS}"),
        });
    }
    shape.item_count = items;
    for index in 0..items {
        // `TextUtils.writeToParcel(item.mText, dest, flags)`: the same
        // `CharSequence` shape the parcelable codec already decodes.
        let text = read_field(FieldOp::CharSequence, parcel)?;
        let html = parcel.read_string8()?;
        // The item's four `writeTypedObject` slots on this image (image dex
        // `ClipData.writeToParcel`: `mIntent`, `mUri`, `mActivityInfo`,
        // `mTextLinks` — there is no `IntentSender` slot, unlike the AOSP
        // source). The share sheet's own shape for `ACTION_SEND` text is "all
        // null"; a non-null payload is a structured refusal, never a guessed
        // skip, unless the caller (the clipboard) models `Uri`/`Intent`.
        let has_intent = parcel.read_int32()? != 0;
        if has_intent {
            if !allow_payloads {
                return Err(unsupported_shape("non-null item payload"));
            }
            read_intent_at(parcel, 0)?;
        }
        let has_uri = parcel.read_int32()? != 0;
        let uri = if has_uri {
            if !allow_payloads {
                return Err(unsupported_shape("non-null item payload"));
            }
            let uri_type = parcel.read_int32()?;
            match uri_type {
                URI_TYPE_NULL => None,
                URI_TYPE_STRING | URI_TYPE_OPAQUE | URI_TYPE_HIERARCHICAL => {
                    parcel.read_string8()?
                }
                other => {
                    return Err(ServiceError::BadRequest {
                        interface: CLIP_DATA_CLASS.into(),
                        method: "readFromParcel".into(),
                        detail: format!("unknown Uri type {other}"),
                    })
                }
            }
        } else {
            None
        };
        for _ in 0..2 {
            if parcel.read_int32()? != 0 {
                return Err(unsupported_shape("non-null item payload"));
            }
        }
        if index == 0 {
            shape.text = match text {
                Value::Str(text) => text,
                _ => None,
            };
            shape.has_text = shape
                .text
                .as_deref()
                .is_some_and(|text| !text.is_empty());
            shape.has_uri = has_uri;
            shape.has_intent = has_intent;
            shape.html = html;
            shape.uri = uri;
        }
    }
    Ok(shape)
}

fn read_nested_intent(parcel: &mut Parcel, depth: usize) -> Result<Value> {
    if parcel.read_int32()? == 0 {
        return Ok(Value::Parcelable(Parcelable::Null));
    }
    Ok(Value::Parcelable(read_intent_at(parcel, depth + 1)?))
}

pub const BUNDLE_MAGIC: u32 = 0x4c44_4e42;

/// Write a `writeBundle` payload in the real `BaseBundle` layout.
/// Android's `String.hashCode` (`s[0]*31^(n-1) + ...`). `ArrayMap` keeps its
/// `mHashes` sorted by this value, and `Parcel.readArrayMap` appends entries in
/// wire order, so the writer must emit them in ascending-hash order.
fn java_string_hash(s: &str) -> i32 {
    s.encode_utf16()
        .fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(c as i32))
}

/// Write an `android.os.Bundle` whose entries are **parcelables**, in the
/// exact wire form API 34's `Parcel.writeValue` produces for
/// `VAL_PARCELABLE`.
///
/// `write_bundle` goes through [`write_dynamic`], which writes a length word
/// after the `VAL_PARCELABLE` tag. The framework's reader
/// (`Parcel.readValue` → `readParcelableInternal`) does **not** expect that
/// word: `Parcel.writeValue`'s `VAL_PARCELABLE` case is
/// `writeParcelable(v, 0)`, i.e. a class-name string followed by the payload.
/// A `Bundle` whose values are parcelables (the `Messenger` callback messages
/// `ConnectivityService` sends) must therefore be written here.
///
/// Entries are emitted in `ArrayMap` order (ascending Java string hash), the
/// same order [`write_bundle`] uses.
pub fn write_parcelable_bundle(parcel: &mut Parcel, entries: &[(&str, &Parcelable)]) -> Result<()> {
    if entries.is_empty() {
        parcel.write_int32(0);
        return Ok(());
    }
    let start = parcel.data_size();
    parcel.write_int32(0);
    parcel.write_int32(BUNDLE_MAGIC as i32);
    let payload_start = parcel.data_size();
    parcel.write_int32(i32::try_from(entries.len()).map_err(|_| bad("bundle too large"))?);
    let mut ordered: Vec<&(&str, &Parcelable)> = entries.iter().collect();
    ordered.sort_by_key(|(key, _)| java_string_hash(key));
    for (key, value) in ordered {
        // `BaseBundle.writeArrayMapInternal` writes the key with `writeString`,
        // and on API 34 `Parcel.writeString` *is* `writeString16`
        // (Parcel.java:1151-1153), so a String16 key is correct here.
        parcel.write_string16(key)?;
        // The value is `Parcel.writeValue`'s wire form: a type tag, then for
        // `VAL_PARCELABLE` a **length prefix** covering the class name plus the
        // payload (`isLengthPrefixed`, Parcel.java:4908-4925). NET6 measured the
        // image reject tag+class+payload (no length) with `BadParcelableException:
        // Unmarshalling unknown type code`, which is what every `Message` a
        // `NetworkCallback` receives is made of.
        let dynamic = match value {
            Parcelable::Null => crate::value::DynamicValue::Null,
            Parcelable::Ordered { .. } | Parcelable::Opaque { .. } => {
                crate::value::DynamicValue::Parcelable((*value).clone())
            }
            Parcelable::Fd(_) => {
                return Err(bad("a bundle value cannot be a bare file descriptor"));
            }
        };
        write_dynamic(parcel, &dynamic)?;
    }
    let payload_end = parcel.data_size();
    let len = payload_end - payload_start
        + parcel.stability_bytes_in_range(payload_start, payload_end);
    parcel.set_data_position(start);
    parcel.write_int32(i32::try_from(len).map_err(|_| bad("bundle too large"))?);
    parcel.set_data_position(payload_end);
    Ok(())
}

/// Write an `android.os.Bundle` (the `writeValue`-based form used by
/// `Settings` and framework metadata).
pub fn write_bundle(parcel: &mut Parcel, bundle: Option<&Bundle>) -> Result<()> {
    match bundle {
        None => {
            parcel.write_int32(-1);
            Ok(())
        }
        Some(b) if b.is_empty() => {
            // `BaseBundle.writeToParcelInner`: an empty bundle is one `0` int.
            parcel.write_int32(0);
            Ok(())
        }
        Some(b) => {
            // Write `[length][magic][size][entries]` directly so file
            // descriptors in the map stay in this parcel's object table (an
            // `appendFrom` of a scratch parcel would lose them). The length is
            // backpatched, exactly like `BaseBundle.writeToParcelInner`.
            //
            // Entries are emitted in `ArrayMap` order: ascending by the key's
            // Java `hashCode`. `Parcel.readArrayMap` calls `ArrayMap.append` in
            // wire order and warns ("New hash ... is before end of array hash")
            // when that order is violated, so insertion order is not enough.
            let start = parcel.data_size();
            parcel.write_int32(0);
            parcel.write_int32(BUNDLE_MAGIC as i32);
            let payload_start = parcel.data_size();
            parcel.write_int32(i32::try_from(b.len()).map_err(|_| bad("bundle too large"))?);
            let mut entries: Vec<&(String, Value)> = b.entries.iter().collect();
            entries.sort_by_key(|(key, _)| java_string_hash(key));
            for (key, value) in entries {
                parcel.write_string16(key)?;
                write_dynamic(parcel, &value_to_dynamic(value)?)?;
            }
            let payload_end = parcel.data_size();
            let len = payload_end - payload_start
                + parcel.stability_bytes_in_range(payload_start, payload_end);
            parcel.set_data_position(start);
            parcel.write_int32(i32::try_from(len).map_err(|_| bad("bundle too large"))?);
            parcel.set_data_position(payload_end);
            Ok(())
        }
    }
}

pub(crate) fn dynamic_to_value(v: crate::value::DynamicValue) -> Value {
    use crate::value::DynamicValue as D;
    match v {
        D::String(s) => Value::Str(s),
        D::Int(i) => Value::Int(i),
        D::Short(s) => Value::Short(s),
        D::Long(l) => Value::Long(l),
        D::Float(f) => Value::Float(f),
        D::Double(d) => Value::Double(d),
        D::Bool(b) => Value::Bool(b),
        D::Byte(b) => Value::Byte(b),
        D::ByteArray(a) => Value::ByteArray(a),
        D::IntArray(a) => Value::IntArray(a),
        D::LongArray(a) => Value::LongArray(a),
        D::StringArray(a) => Value::StringArray(a),
        D::ObjectArray(items) => {
            Value::ObjectArray(items.map(|items| items.into_iter().map(dynamic_to_value).collect()))
        }
        D::List(items) => {
            Value::List(items.map(|items| items.into_iter().map(dynamic_to_value).collect()))
        }
        D::Binder(b) => Value::Binder(b),
        D::Map(m) => Value::Map(Some(m)),
        D::Bundle(b) => Value::Bundle(b),
        v @ (D::Null | D::SparseArray(_) | D::ParcelableArray(_) | D::Raw { .. }) => {
            Value::Dynamic(v)
        }
        D::Parcelable(p) => Value::Parcelable(p),
        D::Skipped { .. } => Value::Skipped,
    }
}

fn value_to_dynamic(v: &Value) -> Result<crate::value::DynamicValue> {
    use crate::value::DynamicValue as D;
    Ok(match v {
        Value::Str(s) => D::String(s.clone()),
        Value::Str8(s) => D::String(s.clone()),
        Value::Int(i) => D::Int(*i),
        Value::Short(s) => D::Short(*s),
        Value::Long(l) => D::Long(*l),
        Value::Float(f) => D::Float(*f),
        Value::Double(d) => D::Double(*d),
        Value::Bool(b) => D::Bool(*b),
        Value::Byte(b) => D::Byte(*b),
        Value::ByteArray(a) => D::ByteArray(a.clone()),
        Value::IntArray(a) => D::IntArray(a.clone()),
        Value::LongArray(a) => D::LongArray(a.clone()),
        Value::StringArray(a) => D::StringArray(a.clone()),
        Value::ObjectArray(items) => D::ObjectArray(
            items
                .as_ref()
                .map(|items| {
                    items
                        .iter()
                        .map(value_to_dynamic)
                        .collect::<Result<Vec<_>>>()
                })
                .transpose()?,
        ),
        Value::List(items) => D::List(
            items
                .as_ref()
                .map(|items| {
                    items
                        .iter()
                        .map(value_to_dynamic)
                        .collect::<Result<Vec<_>>>()
                })
                .transpose()?,
        ),
        Value::Binder(b) => D::Binder(*b),
        Value::Parcelable(p) | Value::TypedObject(p) | Value::NamedParcelable(p) => {
            D::Parcelable(p.clone())
        }
        Value::RawFd(Some(fd)) => D::Parcelable(Parcelable::Fd(Some(
            fd.0.try_clone().map_err(ServiceError::Parcel)?,
        ))),
        Value::RawFd(None) => D::Null,
        Value::Bundle(Some(b)) => D::Bundle(Some(b.clone())),
        Value::Bundle(None) => D::Null,
        Value::Map(Some(entries)) => D::Map(entries.clone()),
        Value::Map(None) => D::Null,
        Value::Dynamic(d) => d.clone(),
        Value::Skipped | Value::Unit => D::Null,
        other => return Err(bad(format!("bundle value not dynamic: {other:?}"))),
    })
}

/// Read the length word `Parcel.readValue` consumes for a **length-prefixed**
/// `VAL_*` type, and return `(declared_bytes, body_start)`.
///
/// AOSP android-14.0.0_r75 `base/core/java/android/os/Parcel.java`: the table of
/// length-prefixed types is `isLengthPrefixed` (lines 4908-4926: `VAL_MAP`,
/// `VAL_PARCELABLE`, `VAL_LIST`, `VAL_SPARSEARRAY`, `VAL_PARCELABLEARRAY`,
/// `VAL_OBJECTARRAY`, `VAL_SERIALIZABLE`), `writeValue` writes the tag, a
/// placeholder and then backpatches `end - start` (lines 2458-2481), and
/// `readValue` reads that word and compares it to the bytes the body consumed
/// (lines 4529-4546). A negative count, or one larger than the bytes left in the
/// parcel, is refused before anything is allocated.
fn read_value_length(parcel: &mut Parcel, tag: i32) -> Result<(usize, usize)> {
    let declared = parcel.read_int32()?;
    if declared < 0 {
        return Err(bad(format!("VAL_{tag} body length {declared} is negative")));
    }
    let declared = declared as usize;
    let start = parcel.data_position();
    // The body may be shorter than its declared length: an imported parcel has
    // had the 4-byte libbinder stability record stripped after each flat object,
    // and the framework's length prefix counts them (see `check_value_length`).
    // Bound the prefix by what the rest of the parcel plus those records can
    // hold, so a hostile length still cannot make the reader skip ahead.
    let strippable = parcel
        .objects()
        .iter()
        .filter(|&&offset| offset >= start)
        .count()
        * 4;
    if declared > parcel.remaining() + strippable {
        return Err(bad(format!(
            "VAL_{tag} body length {declared} exceeds the {} bytes left in the parcel (+{strippable} stripped binder records)",
            parcel.remaining()
        )));
    }
    Ok((declared, start))
}

/// Take the whole length-delimited body as uninterpreted bytes, which is what a
/// lazy `Bundle` value is in `system_server`. `start` and `declared` come from
/// [`read_value_length`]; `class` names the value in a refusal.
///
/// A body with a binder or descriptor object is refused: those need translation
/// between processes, so a byte copy would deliver a false reference.
fn read_opaque_body(
    parcel: &mut Parcel,
    declared: usize,
    start: usize,
    class: &str,
) -> Result<Vec<u8>> {
    if parcel
        .objects()
        .iter()
        .any(|&offset| offset >= start && offset < start + declared)
    {
        return Err(unsupported(&format!(
            "{class} (its body holds a binder or a file descriptor)"
        )));
    }
    if parcel.data_position() > start + declared {
        return Err(unsupported(&format!(
            "{class} (its {declared}-byte length does not cover the class name)"
        )));
    }
    parcel.set_data_position(start);
    Ok(parcel.read_raw_bytes(declared)?)
}

/// `value` as a [`DynamicValue`](crate::value::DynamicValue) that
/// [`write_dynamic`] can encode, or `None`.
pub(crate) fn encodable_dynamic(value: &Value) -> Option<crate::value::DynamicValue> {
    let value = value_to_dynamic(value).ok()?;
    write_dynamic(&mut Parcel::new(), &value).ok()?;
    Some(value)
}

/// Read the body of a `writeValue` type that has no length word and a layout
/// that gives its own size (`Parcel.writeValue(int, Object)`,
/// Parcel.java:2574-2675), as uninterpreted bytes.
///
/// A styled `CharSequence` element is refused: its spans have no length.
fn read_raw_value(parcel: &mut Parcel, tag: i32) -> Result<crate::value::DynamicValue> {
    let start = parcel.data_position();
    let size = match tag {
        val::CHAR => 4,
        val::SIZE | val::SIZEF => 8,
        val::PERSISTABLEBUNDLE => match parcel.read_int32()? {
            length if length > 0 => 8 + length as usize,
            _ => 4,
        },
        val::CHARSEQUENCEARRAY => {
            for _ in 0..parcel.read_int32()? {
                read_char_sequence(parcel)?;
            }
            parcel.data_position() - start
        }
        _ => {
            let width = if tag == val::DOUBLEARRAY { 8 } else { 4 };
            4 + parcel.read_int32()?.max(0) as usize * width
        }
    };
    let body = read_opaque_body(parcel, size, start, &format!("VAL_{tag}"))?;
    Ok(crate::value::DynamicValue::Raw { tag, body })
}

/// Read `VAL_PARCELABLEARRAY` (`Parcel.writeParcelableArray`): a count, then a
/// class name and a payload per element.
///
/// The elements have no length words, so one class without a codec makes the
/// whole body opaque, with the refusals of [`read_opaque_body`].
fn read_parcelable_array(parcel: &mut Parcel) -> Result<crate::value::DynamicValue> {
    let (declared, start) = read_value_length(parcel, val::PARCELABLEARRAY)?;
    let count = parcel.read_int32()?;
    if count < 0 {
        return Err(bad(format!("VAL_PARCELABLEARRAY count {count} is negative")));
    }
    let mut items = Vec::with_capacity((count as usize).min(parcel.remaining() / 4));
    for _ in 0..count {
        let Some(class) = parcel.read_string16()? else {
            items.push(Parcelable::Null);
            continue;
        };
        match read_known_payload(&class, parcel)? {
            Some(item) => items.push(item),
            None => {
                return Ok(crate::value::DynamicValue::Raw {
                    tag: val::PARCELABLEARRAY,
                    body: read_opaque_body(parcel, declared, start, &class)?,
                })
            }
        }
    }
    check_value_length(parcel, declared, start, val::PARCELABLEARRAY)?;
    Ok(crate::value::DynamicValue::ParcelableArray(items))
}

/// `Parcel.writeParcelable`: the class name (null for a null value), then the
/// `writeToParcel` body.
fn write_named_parcelable(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    match value {
        Parcelable::Null => {
            parcel.write_string16_opt(None)?;
            Ok(())
        }
        Parcelable::Ordered { class, .. } => {
            parcel.write_string16(class)?;
            write_payload(parcel, value)
        }
        Parcelable::Opaque { body, .. } => {
            parcel.write_raw_bytes(body);
            Ok(())
        }
        Parcelable::Fd(fd) => {
            // Match `ParcelFileDescriptor.writeToParcel`: the `mCommFd`
            // presence marker followed by the fd (see the spec above).
            parcel.write_string16("android.os.ParcelFileDescriptor")?;
            parcel.write_int32(0);
            write_fd(
                parcel,
                &Value::RawFd(fd.as_ref().and_then(|f| f.try_clone().ok()).map(RawFdValue)),
            )
        }
    }
}

/// Where AOSP's `readValue` logs `Slog.wtfStack` ("… consumed N bytes, but M
/// expected", Parcel.java:4539-4543) on a length mismatch, Raydo refuses: a
/// desynchronised parcel must never be handed to the next field reader.
fn check_value_length(parcel: &Parcel, declared: usize, start: usize, tag: i32) -> Result<()> {
    let actual = parcel.data_position().saturating_sub(start);
    if actual == declared {
        return Ok(());
    }
    // A parcel imported from the guest wire has had the 4-byte libbinder
    // stability record stripped after every flat object (`peer::import_parcel`),
    // but a length prefix the *framework* wrote still counts those records. The
    // import records every object offset, so the only accepted difference is
    // exactly 4 bytes per binder inside this body — anything else is a real
    // desync and is refused.
    let stripped = parcel.stability_bytes_in_range(start, start + actual);
    if actual + stripped == declared {
        return Ok(());
    }
    Err(bad(format!(
        "VAL_{tag} body consumed {actual} bytes but declared {declared} ({stripped} bytes of binder stability records were stripped on import)"
    )))
}

/// Write a length-prefixed `writeValue` body exactly as `Parcel.writeValue`
/// does (android-14.0.0_r75 `base/core/java/android/os/Parcel.java:2458-2481`):
/// the tag, a backpatched byte count of everything after it, then the body.
/// The count includes the stability records the wire form adds
/// ([`Parcel::stability_bytes_in_range`]).
fn write_value_length_prefixed(
    parcel: &mut Parcel,
    tag: i32,
    body: impl FnOnce(&mut Parcel) -> Result<()>,
) -> Result<()> {
    parcel.write_int32(tag);
    let length_at = parcel.data_size();
    parcel.write_int32(0);
    let start = parcel.data_size();
    body(parcel)?;
    let end = parcel.data_size();
    let length = end - start + parcel.stability_bytes_in_range(start, end);
    parcel.set_data_position(length_at);
    parcel.write_int32(i32::try_from(length).map_err(|_| bad("writeValue body too large"))?);
    parcel.set_data_position(end);
    Ok(())
}

/// Read a `writeValue` payload.
pub fn read_dynamic(parcel: &mut Parcel) -> Result<crate::value::DynamicValue> {
    use crate::value::DynamicValue as D;
    let tag = parcel.read_int32()?;
    Ok(match tag {
        val::NULL => D::Null,
        val::STRING => D::String(parcel.read_string16()?),
        val::CHARSEQUENCE => D::String(read_char_sequence(parcel)?),
        val::INTEGER => D::Int(parcel.read_int32()?),
        val::SHORT => D::Short(
            i16::try_from(parcel.read_int32()?).map_err(|_| bad("VAL_SHORT out of range"))?,
        ),
        val::LONG => D::Long(parcel.read_int64()?),
        val::FLOAT => D::Float(parcel.read_float()?),
        val::DOUBLE => D::Double(parcel.read_double()?),
        val::BOOLEAN => D::Bool(parcel.read_bool()?),
        val::BYTE => D::Byte(parcel.read_byte()?),
        val::BYTEARRAY => D::ByteArray(parcel.read_byte_array()?),
        val::INTARRAY => D::IntArray(parcel.read_int32_array()?),
        val::STRINGARRAY => D::StringArray(parcel.read_string16_array()?),
        // `VAL_LIST` is length-prefixed too (`isLengthPrefixed`, Parcel.java
        // 4914-4924): the length word precedes `writeList`'s size + element
        // `writeValue` payloads. The Bluetooth bonded-device result is one.
        val::LIST => {
            let (declared, start) = read_value_length(parcel, val::LIST)?;
            let size = parcel.read_int32()?;
            if size < 0 {
                return Err(ServiceError::BadRequest {
                    interface: "bundle".into(),
                    method: "readValue".into(),
                    detail: format!("VAL_LIST count {size} is negative"),
                });
            }
            // Guest-controlled count: each element is at least one 4-byte tag.
            let cap = (size as usize).min(parcel.remaining() / 4);
            let mut items = Vec::with_capacity(cap);
            for _ in 0..size {
                items.push(read_dynamic(parcel)?);
            }
            check_value_length(parcel, declared, start, val::LIST)?;
            D::List(Some(items))
        }
        // `VAL_OBJECTARRAY` is length-prefixed (`Parcel.isLengthPrefixed`,
        // Parcel.java:4908-4926; writer `writeArray` at 2670, reader at 4820).
        // It is how the SMS_RECEIVED broadcast carries its `Object[]` of
        // `byte[]` PDUs, so the module path must model it exactly.
        val::OBJECTARRAY => {
            let (declared, start) = read_value_length(parcel, val::OBJECTARRAY)?;
            let size = parcel.read_int32()?;
            if size < 0 {
                return Err(ServiceError::BadRequest {
                    interface: "bundle".into(),
                    method: "readValue".into(),
                    detail: format!("VAL_OBJECTARRAY count {size} is negative"),
                });
            }
            let cap = (size as usize).min(parcel.remaining() / 4);
            let mut items = Vec::with_capacity(cap);
            for _ in 0..size {
                items.push(read_dynamic(parcel)?);
            }
            check_value_length(parcel, declared, start, val::OBJECTARRAY)?;
            D::ObjectArray(Some(items))
        }
        val::IBINDER => D::Binder(parcel.read_strong_binder()?),
        val::PARCELABLE => {
            // `VAL_PARCELABLE` is length-prefixed (`isLengthPrefixed`,
            // Parcel.java:4908-4926; the writer is `writeValue` at 2458-2481 +
            // `writeParcelable` at 2688 + case 2594-2595), and the length covers
            // the class name *and* the `writeToParcel` body.
            let (declared, start) = read_value_length(parcel, val::PARCELABLE)?;
            let value = match parcel.read_string16()? {
                // `readParcelableCreatorInternal` returns null for a null class
                // name (Parcel.java:5081-5085) and `readParcelableInternal`
                // turns that into a null Parcelable (5006-5011): a null name is
                // a null value, not a malformed parcel.
                None => D::Null,
                Some(class) => match read_known_payload(&class, parcel)? {
                    Some(payload) => {
                        // Name the class when the declared body is not what the
                        // codec consumed: a bare byte count does not say which
                        // parcelable's table is short.
                        check_value_length(parcel, declared, start, val::PARCELABLE)
                            .map_err(|error| bad(format!("{class}: {error}")))?;
                        D::Parcelable(payload)
                    }
                    None => {
                        let body = read_opaque_body(parcel, declared, start, &class)?;
                        D::Parcelable(Parcelable::Opaque { class, body })
                    }
                }
            };
            check_value_length(parcel, declared, start, val::PARCELABLE)?;
            value
        }
        val::MAP => {
            // `VAL_MAP` is length-prefixed too (`isLengthPrefixed`,
            // Parcel.java:4908-4926): the length word precedes `writeMap`'s
            // size + alternating key/value `writeValue` payloads
            // (`writeMap`, Parcel.java:2586; `readHashMapInternal` 5432).
            // `Settings$NameValueCache` reads the `LIST_config` reply's `value`
            // key as one of these.
            let (declared, start) = read_value_length(parcel, val::MAP)?;
            let size = parcel.read_int32()?;
            let value = if size < 0 {
                D::Null
            } else {
                // Guest-controlled count: every entry is at least two 4-byte
                // `writeValue` type tags, so never reserve more than the parcel
                // can hold (sandbox §5 gate 1; a hostile `i32::MAX` must not
                // allocate). Truncation is still caught by the reads below.
                let cap = (size as usize).min(parcel.remaining() / 8);
                let mut entries = Vec::with_capacity(cap);
                for _ in 0..size {
                    let k = read_dynamic(parcel)?;
                    let v = read_dynamic(parcel)?;
                    entries.push((k, v));
                }
                D::Map(entries)
            };
            check_value_length(parcel, declared, start, val::MAP)?;
            value
        }
        val::SPARSEARRAY => {
            // `Parcel.writeSparseArray`: `writeInt(size)`, then for each entry
            // `writeInt(key)` + `writeValue(value)`; the whole body is
            // length-prefixed by `writeValue`.
            let (declared, start) = read_value_length(parcel, val::SPARSEARRAY)?;
            let size = parcel.read_int32()?;
            let mut entries = Vec::new();
            if size >= 0 {
                // Guest-controlled count: an entry is at least 8 bytes (key +
                // one value type tag), so never reserve more than the parcel
                // can hold.
                entries.reserve((size as usize).min(parcel.remaining() / 8));
                for _ in 0..size {
                    let key = parcel.read_int32()?;
                    entries.push((key, read_dynamic(parcel)?));
                }
            }
            check_value_length(parcel, declared, start, val::SPARSEARRAY)?;
            D::SparseArray(entries)
        }
        val::BUNDLE => D::Bundle(read_bundle(parcel)?),
        val::SERIALIZABLE => {
            let (declared, start) = read_value_length(parcel, val::SERIALIZABLE)?;
            D::Raw {
                tag,
                body: read_opaque_body(parcel, declared, start, "java.io.Serializable")?,
            }
        }
        val::PARCELABLEARRAY => read_parcelable_array(parcel)?,
        val::LONGARRAY => D::LongArray(parcel.read_int64_array()?),
        val::CHAR
        | val::BOOLEANARRAY
        | val::CHARSEQUENCEARRAY
        | val::PERSISTABLEBUNDLE
        | val::SIZE
        | val::SIZEF
        | val::DOUBLEARRAY
        | val::SHORTARRAY
        | val::CHARARRAY
        | val::FLOATARRAY => read_raw_value(parcel, tag)?,
        other => {
            // We cannot know the payload width of an unmodelled tag. Fail loudly
            // rather than desynchronising the rest of the parcel.
            return Err(ServiceError::BadRequest {
                interface: "bundle".into(),
                method: "readValue".into(),
                detail: format!("unmodelled Parcel.VAL_* tag {other}"),
            });
        }
    })
}

/// Write a `writeValue` payload.
pub fn write_dynamic(parcel: &mut Parcel, value: &crate::value::DynamicValue) -> Result<()> {
    use crate::value::DynamicValue as D;
    match value {
        D::Null => parcel.write_int32(val::NULL),
        D::String(s) => {
            parcel.write_int32(val::STRING);
            parcel.write_string16_opt(s.as_deref())?;
        }
        D::Int(i) => {
            parcel.write_int32(val::INTEGER);
            parcel.write_int32(*i);
        }
        D::Short(s) => {
            parcel.write_int32(val::SHORT);
            parcel.write_int32(i32::from(*s));
        }
        D::Long(l) => {
            parcel.write_int32(val::LONG);
            parcel.write_int64(*l);
        }
        D::Float(f) => {
            parcel.write_int32(val::FLOAT);
            parcel.write_float(*f);
        }
        D::Double(d) => {
            parcel.write_int32(val::DOUBLE);
            parcel.write_double(*d);
        }
        D::Bool(b) => {
            parcel.write_int32(val::BOOLEAN);
            parcel.write_bool(*b);
        }
        D::Byte(b) => {
            parcel.write_int32(val::BYTE);
            parcel.write_byte(*b);
        }
        D::ByteArray(a) => {
            parcel.write_int32(val::BYTEARRAY);
            parcel.write_byte_array(a.as_deref())?;
        }
        D::IntArray(a) => {
            parcel.write_int32(val::INTARRAY);
            parcel.write_int32_array(a.as_deref())?;
        }
        D::StringArray(a) => {
            parcel.write_int32(val::STRINGARRAY);
            let refs: Option<Vec<Option<&str>>> =
                a.as_ref().map(|v| v.iter().map(Option::as_deref).collect());
            parcel.write_string16_array_nullable(refs.as_deref())?;
        }
        D::Binder(b) => {
            parcel.write_int32(val::IBINDER);
            parcel.write_strong_binder_opt(*b);
        }
        D::List(items) => match items {
            // `writeValue(null)` is `VAL_NULL`; `writeList` is only reached for
            // a non-null List.
            None => parcel.write_int32(val::NULL),
            Some(items) => {
                write_value_length_prefixed(parcel, val::LIST, |parcel| {
                    parcel.write_int32(
                        i32::try_from(items.len()).map_err(|_| bad("list too large"))?,
                    );
                    for item in items {
                        write_dynamic(parcel, item)?;
                    }
                    Ok(())
                })?;
            }
        },
        D::ObjectArray(items) => match items {
            // `writeValue(null)` is `VAL_NULL`; `writeArray` is never reached
            // for a null array (Parcel.java:2560 checks `value instanceof
            // Object[]` after the null branch).
            None => parcel.write_int32(val::NULL),
            Some(items) => {
                write_value_length_prefixed(parcel, val::OBJECTARRAY, |parcel| {
                    parcel.write_int32(
                        i32::try_from(items.len()).map_err(|_| bad("object array too large"))?,
                    );
                    for item in items {
                        write_dynamic(parcel, item)?;
                    }
                    Ok(())
                })?;
            }
        },
        D::LongArray(a) => {
            parcel.write_int32(val::LONGARRAY);
            parcel.write_int64_array(a.as_deref())?;
        }
        D::Parcelable(p) => {
            // `VAL_PARCELABLE` is length-prefixed (`isLengthPrefixed`,
            // Parcel.java:4908-4926) and the count covers the class name plus
            // the `writeToParcel` body (`writeValue` 2458-2481, case 2594-2595).
            write_value_length_prefixed(parcel, val::PARCELABLE, |parcel| {
                write_named_parcelable(parcel, p)
            })?;
        }
        D::Map(entries) => {
            // `VAL_MAP` is length-prefixed (`isLengthPrefixed`,
            // Parcel.java:4908-4926) and `writeMap` (Parcel.java:2586) is the
            // body: size then alternating `writeValue` pairs. A `HashMap` is
            // written as `VAL_MAP` (it is a `Map`, so `writeValue` never reaches
            // the `Serializable` branch).
            write_value_length_prefixed(parcel, val::MAP, |parcel| {
                parcel.write_int32(i32::try_from(entries.len()).map_err(|_| bad("map too large"))?);
                for (k, v) in entries {
                    write_dynamic(parcel, k)?;
                    write_dynamic(parcel, v)?;
                }
                Ok(())
            })?;
        }
        D::Bundle(bundle) => {
            // `VAL_BUNDLE` is NOT length-prefixed by `Parcel.writeValue`
            // (it carries `BaseBundle`'s own length + magic header).
            parcel.write_int32(val::BUNDLE);
            write_bundle(parcel, bundle.as_ref())?;
        }
        D::SparseArray(entries) => {
            write_value_length_prefixed(parcel, val::SPARSEARRAY, |parcel| {
                parcel.write_int32(
                    i32::try_from(entries.len()).map_err(|_| bad("VAL_SPARSEARRAY too large"))?,
                );
                for (key, value) in entries {
                    parcel.write_int32(*key);
                    write_dynamic(parcel, value)?;
                }
                Ok(())
            })?;
        }
        D::ParcelableArray(items) => {
            write_value_length_prefixed(parcel, val::PARCELABLEARRAY, |parcel| {
                parcel.write_int32(
                    i32::try_from(items.len()).map_err(|_| bad("parcelable array too large"))?,
                );
                for item in items {
                    write_named_parcelable(parcel, item)?;
                }
                Ok(())
            })?;
        }
        D::Raw { tag, body } if matches!(*tag, val::SERIALIZABLE | val::PARCELABLEARRAY) => {
            write_value_length_prefixed(parcel, *tag, |parcel| {
                parcel.write_raw_bytes(body);
                Ok(())
            })?;
        }
        D::Raw { tag, body } => {
            parcel.write_int32(*tag);
            parcel.write_raw_bytes(body);
        }
        D::Skipped { tag } => {
            return Err(unsupported(&format!(
                "Bundle value with VAL_* tag {tag} (Raydo recorded no value)"
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// file descriptors
// ---------------------------------------------------------------------------

fn read_fd(parcel: &mut Parcel) -> Result<Option<raydo_parcel::ParcelFd>> {
    match parcel.read_file_descriptor()? {
        None => Ok(None),
        Some(raw) => {
            // The parcel owns the descriptor; wrap a duplicate for the caller.
            let borrowed = parcel
                .borrowed_file_descriptor(raw)
                .ok_or_else(|| bad("parcel does not own the fd it returned"))?;
            raydo_parcel::ParcelFd::dup(borrowed)
                .map(Some)
                .map_err(ServiceError::Parcel)
        }
    }
}

fn write_fd(parcel: &mut Parcel, value: &Value) -> Result<()> {
    match value {
        Value::RawFd(Some(fd)) => parcel
            .write_dup_file_descriptor(fd.as_fd())
            .map_err(ServiceError::Parcel),
        Value::RawFd(None) | Value::Skipped => {
            parcel.write_int32(0);
            Ok(())
        }
        _ => Err(bad(format!("expected fd, got {value:?}"))),
    }
}

// ---------------------------------------------------------------------------
// DisplayCutout$ParcelableWrapper.writeCutoutToParcel
// ---------------------------------------------------------------------------

/// The class name Raydo uses for a decoded `writeCutoutToParcel` value.
///
/// The wire form is *not* `DisplayCutout.writeToParcel` (there is none):
/// `ParcelableWrapper.writeCutoutToParcel` writes an `int` variant marker
/// (`-1` null, `0` `NO_CUTOUT`, `1` geometry) and the geometry inline
/// (`frameworks/base/core/java/android/view/DisplayCutout.java:1462-1483`).
pub const DISPLAY_CUTOUT_CLASS: &str = "android.view.DisplayCutout";

/// `DisplayCutout.Bounds.BOUNDS_POSITION_LENGTH`: the framework reads the
/// bounding rects into a preallocated `Rect[4]`.
pub const CUTOUT_BOUNDS_LEN: usize = 4;

/// Read a `writeTypedObject` field (presence marker + bare payload).
fn read_typed_class(parcel: &mut Parcel, class: &str) -> Result<Value> {
    if parcel.read_int32()? == 0 {
        Ok(Value::Parcelable(Parcelable::Null))
    } else {
        Ok(Value::Parcelable(read_payload(class, parcel)?))
    }
}

/// Write a `writeTypedObject` field (presence marker + bare payload).
fn write_typed_value(parcel: &mut Parcel, value: &Value) -> Result<()> {
    match expect_parcelable(value)? {
        Parcelable::Null => {
            parcel.write_int32(0);
            Ok(())
        }
        p @ Parcelable::Ordered { .. } => {
            parcel.write_int32(1);
            write_payload(parcel, p)
        }
        Parcelable::Fd(_) | Parcelable::Opaque { .. } => {
            Err(bad("typed parcelable is an fd or opaque"))
        }
    }
}

const ICON_TYPE_BITMAP: i32 = 1;
const ICON_TYPE_RESOURCE: i32 = 2;
const ICON_TYPE_DATA: i32 = 3;
const ICON_TYPE_URI: i32 = 4;
const ICON_TYPE_ADAPTIVE_BITMAP: i32 = 5;
const ICON_TYPE_URI_ADAPTIVE_BITMAP: i32 = 6;

/// The trailing tint/`BlendMode` fields every `Icon` writes.
fn read_icon_tail(parcel: &mut Parcel, values: &mut Vec<Value>) -> Result<()> {
    let present = parcel.read_int32()? != 0;
    // `ColorStateList.writeToParcel` is not modelled; a tinted icon is refused
    // rather than mis-read.
    if present {
        return Err(unsupported("android.content.res.ColorStateList"));
    }
    values.push(Value::Cond {
        present: false,
        values: Vec::new(),
    });
    values.push(Value::Int(parcel.read_int32()?)); // BlendMode.toValue
    Ok(())
}

/// `android.graphics.drawable.Icon.writeToParcel` (`Icon.java:1224-1260`).
///
/// The type tag selects the branch; the resource, URI and data branches are
/// modelled (a notification's `setSmallIcon(resId)` becomes a resource icon),
/// a bitmap icon is a structured `UnsupportedParcelable`. The value keeps the
/// read order so `write_icon` re-emits the same bytes.
fn read_icon(parcel: &mut Parcel) -> Result<Parcelable> {
    let kind = parcel.read_int32()?;
    let mut values = vec![Value::Int(kind)];
    match kind {
        ICON_TYPE_RESOURCE => {
            // The image's `Icon.writeToParcel` writes the package and the id and
            // nothing else for a resource icon (no `useMonochrome`/`insetScale`:
            // those are newer than android-34's `Icon`; the boot DEX scan is
            // `writeString`, `writeInt`, then the tint marker).
            values.push(Value::Str(parcel.read_string16()?)); // resPackage
            values.push(Value::Int(parcel.read_int32()?)); // resId
        }
        ICON_TYPE_URI | ICON_TYPE_URI_ADAPTIVE_BITMAP => {
            values.push(Value::Str(parcel.read_string16()?)); // uriString
        }
        ICON_TYPE_DATA => {
            values.push(Value::ByteArray(parcel.read_byte_array()?));
        }
        ICON_TYPE_BITMAP | ICON_TYPE_ADAPTIVE_BITMAP => {
            values.push(Value::Parcelable(read_bitmap(parcel)?));
        }
        other => return Err(bad(format!("unmodelled Icon type {other}"))),
    }
    read_icon_tail(parcel, &mut values)?;
    Ok(Parcelable::ordered(ICON_CLASS, values))
}

/// The writer for [`read_icon`]'s value shape.
fn write_icon(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    let Parcelable::Ordered { class, values } = value else {
        return Err(bad("Icon payload is not an ordered parcelable"));
    };
    if class != ICON_CLASS {
        return Err(bad(format!("expected {ICON_CLASS}, got {class}")));
    }
    let kind = expect_int(values.first().ok_or_else(|| bad("Icon without a type"))?)?;
    parcel.write_int32(kind);
    match kind {
        ICON_TYPE_RESOURCE => {
            parcel.write_string16_opt(expect_str(&values[1])?)?;
            parcel.write_int32(expect_int(&values[2])?);
        }
        ICON_TYPE_URI | ICON_TYPE_URI_ADAPTIVE_BITMAP => {
            parcel.write_string16_opt(expect_str(&values[1])?)?;
        }
        ICON_TYPE_DATA => parcel.write_byte_array(expect_byte_array(&values[1])?)?,
        ICON_TYPE_BITMAP | ICON_TYPE_ADAPTIVE_BITMAP => {
            write_bitmap(parcel, expect_parcelable(&values[1])?)?;
        }
        other => return Err(bad(format!("unmodelled Icon type {other}"))),
    }
    let tint_index = match kind {
        ICON_TYPE_RESOURCE => 3,
        ICON_TYPE_DATA
        | ICON_TYPE_URI
        | ICON_TYPE_URI_ADAPTIVE_BITMAP
        | ICON_TYPE_BITMAP
        | ICON_TYPE_ADAPTIVE_BITMAP => 2,
        _ => unreachable!(),
    };
    match values.get(tint_index) {
        Some(Value::Cond { present: false, .. }) => parcel.write_int32(0),
        _ => return Err(unsupported("android.content.res.ColorStateList")),
    }
    let blend = values
        .get(tint_index + 1)
        .ok_or_else(|| bad("Icon without a BlendMode value"))?;
    parcel.write_int32(expect_int(blend)?);
    Ok(())
}

pub const ICON_CLASS: &str = "android.graphics.drawable.Icon";
pub const BITMAP_CLASS: &str = "android.graphics.Bitmap";
pub const REMOTE_INPUT_CLASS: &str = "android.app.RemoteInput";
pub const REMOTE_VIEWS_CLASS: &str = "android.widget.RemoteViews";
const REMOTE_VIEWS_ACTION_CLASS: &str = "android.widget.RemoteViews$Action";
const CLIP_DATA_PARCEL_CLASS: &str = "android.content.ClipData";
const CLIP_ITEM_CLASS: &str = "android.content.ClipData$Item";
pub(crate) const CLIP_ITEMS: usize = 8;
pub(crate) const CLIP_ITEM_INTENT: usize = 2;
pub(crate) const CLIP_ITEM_URI: usize = 3;
const URI_CLASS: &str = "android.net.Uri";
/// The codec key for `android.appwidget.PendingHostUpdate`.
pub const PENDING_HOST_UPDATE_CLASS: &str = "android.appwidget.PendingHostUpdate";
const APPWIDGET_PROVIDER_INFO_CLASS: &str = "android.appwidget.AppWidgetProviderInfo";
/// The codec key for `android.content.IntentSender`.
pub const INTENT_SENDER_CLASS: &str = "android.content.IntentSender";
const REMOTE_RESPONSE_CLASS: &str = "android.widget.RemoteViews$RemoteResponse";

const BITMAP_BLOB_IN_PLACE: i32 = 0;
const BITMAP_BLOB_ASHMEM: i32 = 1;
/// `RecordingCanvas.MAX_BITMAP_SIZE`: Android refuses to draw a larger bitmap.
const MAX_BITMAP_BYTES: usize = 100 * 1024 * 1024;

/// Copy the pixels of a `Bitmap` that the sender put in shared memory
/// (`writeBlobFromFd` in `Bitmap.cpp`: size, then a `ParcelFileDescriptor`).
fn read_ashmem_blob(parcel: &mut Parcel) -> Result<Vec<u8>> {
    let size = usize::try_from(parcel.read_int32()?)
        .ok()
        .filter(|size| *size <= MAX_BITMAP_BYTES)
        .ok_or_else(|| bad("Bitmap ashmem blob size is out of range"))?;
    if parcel.read_int32()? != 1 || parcel.read_int32()? != 0 {
        return Err(bad("Bitmap ashmem blob without a plain ParcelFileDescriptor"));
    }
    let fd = parcel
        .read_file_descriptor()?
        .and_then(|raw| parcel.borrowed_file_descriptor(raw))
        .filter(|fd| raydo_parcel::ParcelFd::is_shared_memory(*fd))
        .ok_or_else(|| bad("Bitmap ashmem blob without a shared memory descriptor"))?;
    let file = std::fs::File::from(raydo_parcel::ParcelFd::dup(fd)?.into_owned());
    let unreadable = |error: std::io::Error| bad(format!("Bitmap ashmem blob: {error}"));
    if file.metadata().map_err(unreadable)?.len() < size as u64 {
        return Err(bad("Bitmap ashmem blob is smaller than its size"));
    }
    let mut pixels = vec![0; size];
    std::os::unix::fs::FileExt::read_exact_at(&file, &mut pixels, 0).map_err(unreadable)?;
    Ok(pixels)
}

fn write_ashmem_blob(parcel: &mut Parcel, pixels: &[u8]) -> Result<()> {
    let size = i32::try_from(pixels.len()).map_err(|_| bad("Bitmap is too large"))?;
    let memfd = raydo_parcel::ParcelFd::memfd("bitmap")?;
    let file = std::fs::File::from(raydo_parcel::ParcelFd::dup(memfd.as_fd())?.into_owned());
    std::os::unix::fs::FileExt::write_all_at(&file, pixels, 0)
        .map_err(|error| bad(format!("Bitmap ashmem blob: {error}")))?;
    parcel.write_int32(BITMAP_BLOB_ASHMEM);
    parcel.write_int32(size);
    parcel.write_int32(1);
    parcel.write_int32(0);
    parcel.write_file_descriptor(memfd.as_fd())?;
    Ok(())
}

pub(crate) fn read_bitmap(parcel: &mut Parcel) -> Result<Parcelable> {
    let mutable = parcel.read_int32()?;
    let color_type = parcel.read_int32()?;
    let alpha_type = parcel.read_int32()?;
    let color_space = parcel.read_byte_array()?;
    let width = parcel.read_int32()?;
    let height = parcel.read_int32()?;
    let row_bytes = parcel.read_int32()?;
    let density = parcel.read_int32()?;
    let blob_kind = parcel.read_int32()?;
    let blob = match blob_kind {
        BITMAP_BLOB_IN_PLACE => parcel.read_byte_array()?,
        BITMAP_BLOB_ASHMEM => Some(read_ashmem_blob(parcel)?),
        other => return Err(bad(format!("Bitmap blob type {other}"))),
    };
    let gainmap = parcel.read_int32()?;
    if gainmap != 0 {
        return Err(unsupported("android.graphics.Bitmap with a gainmap"));
    }
    Ok(Parcelable::ordered(
        BITMAP_CLASS,
        vec![
            Value::Int(mutable),
            Value::Int(color_type),
            Value::Int(alpha_type),
            Value::ByteArray(color_space),
            Value::Int(width),
            Value::Int(height),
            Value::Int(row_bytes),
            Value::Int(density),
            Value::Int(blob_kind),
            Value::ByteArray(blob),
            Value::Int(gainmap),
        ],
    ))
}

fn write_bitmap(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    let Parcelable::Ordered { class, values } = value else {
        return Err(bad("Bitmap payload is not an ordered parcelable"));
    };
    if class != BITMAP_CLASS || values.len() != 11 {
        return Err(bad(format!("expected {BITMAP_CLASS} with 11 fields")));
    }
    parcel.write_int32(expect_int(&values[0])?);
    parcel.write_int32(expect_int(&values[1])?);
    parcel.write_int32(expect_int(&values[2])?);
    parcel.write_byte_array(expect_byte_array(&values[3])?)?;
    parcel.write_int32(expect_int(&values[4])?);
    parcel.write_int32(expect_int(&values[5])?);
    parcel.write_int32(expect_int(&values[6])?);
    parcel.write_int32(expect_int(&values[7])?);
    let blob = expect_byte_array(&values[9])?;
    match expect_int(&values[8])? {
        BITMAP_BLOB_IN_PLACE => {
            parcel.write_int32(BITMAP_BLOB_IN_PLACE);
            parcel.write_byte_array(blob)?;
        }
        BITMAP_BLOB_ASHMEM => {
            let blob = blob.ok_or_else(|| bad("Bitmap ashmem blob without pixels"))?;
            write_ashmem_blob(parcel, blob)?;
        }
        other => return Err(bad(format!("Bitmap blob type {other}"))),
    }
    let gainmap = expect_int(&values[10])?;
    if gainmap != 0 {
        return Err(unsupported("android.graphics.Bitmap with a gainmap"));
    }
    parcel.write_int32(gainmap);
    Ok(())
}

fn read_wire_string_list(parcel: &mut Parcel) -> Result<Value> {
    let n = parcel.read_int32()?;
    if n < 0 {
        return Ok(Value::StringList(None));
    }
    let mut items = Vec::with_capacity((n as usize).min(parcel.remaining()));
    for _ in 0..n {
        items.push(parcel.read_string16()?);
    }
    Ok(Value::StringList(Some(items)))
}

fn write_wire_string_list(parcel: &mut Parcel, value: &Value) -> Result<()> {
    let items = match value {
        Value::StringList(None) | Value::StringArray(None) => None,
        Value::StringList(Some(items)) | Value::StringArray(Some(items)) => Some(items),
        other => return Err(bad(format!("expected a string list, got {other:?}"))),
    };
    match items {
        None => parcel.write_int32(-1),
        Some(items) => {
            parcel.write_int32(
                i32::try_from(items.len()).map_err(|_| bad("string list too large"))?,
            );
            for item in items {
                parcel.write_string16_opt(item.as_deref())?;
            }
        }
    }
    Ok(())
}

fn read_remote_input(parcel: &mut Parcel) -> Result<Parcelable> {
    let key = Value::Str(parcel.read_string16()?);
    let label = read_field(FieldOp::CharSequence, parcel)?;
    let choice_count = parcel.read_int32()?;
    let choices = if choice_count < 0 {
        Value::List(None)
    } else {
        let mut items = Vec::with_capacity((choice_count as usize).min(parcel.remaining()));
        for _ in 0..choice_count {
            items.push(read_field(FieldOp::CharSequence, parcel)?);
        }
        Value::List(Some(items))
    };
    let flags = Value::Int(parcel.read_int32()?);
    let edit = Value::Int(parcel.read_int32()?);
    let extras = Value::Bundle(read_bundle(parcel)?);
    let set_count = parcel.read_int32()?;
    let allowed = if set_count < 0 {
        Value::List(None)
    } else {
        let mut items = Vec::with_capacity((set_count as usize).min(parcel.remaining()));
        for _ in 0..set_count {
            items.push(Value::Dynamic(read_dynamic(parcel)?));
        }
        Value::List(Some(items))
    };
    Ok(Parcelable::ordered(
        REMOTE_INPUT_CLASS,
        vec![key, label, choices, flags, edit, extras, allowed],
    ))
}

fn write_remote_input(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    let Parcelable::Ordered { class, values } = value else {
        return Err(bad("RemoteInput payload is not an ordered parcelable"));
    };
    if class != REMOTE_INPUT_CLASS || values.len() != 7 {
        return Err(bad(format!("expected {REMOTE_INPUT_CLASS} with 7 fields")));
    }
    parcel.write_string16_opt(expect_str(&values[0])?)?;
    write_field(FieldOp::CharSequence, parcel, &values[1])?;
    match &values[2] {
        Value::List(None) => parcel.write_int32(-1),
        Value::List(Some(items)) => {
            parcel.write_int32(
                i32::try_from(items.len()).map_err(|_| bad("RemoteInput choices too large"))?,
            );
            for item in items {
                write_field(FieldOp::CharSequence, parcel, item)?;
            }
        }
        other => return Err(bad(format!("expected RemoteInput choices, got {other:?}"))),
    }
    parcel.write_int32(expect_int(&values[3])?);
    parcel.write_int32(expect_int(&values[4])?);
    write_bundle(parcel, expect_bundle(&values[5])?)?;
    match &values[6] {
        Value::List(None) => parcel.write_int32(-1),
        Value::List(Some(items)) => {
            parcel.write_int32(
                i32::try_from(items.len()).map_err(|_| bad("RemoteInput data types too large"))?,
            );
            for item in items {
                let Value::Dynamic(d) = item else {
                    return Err(bad("RemoteInput data type is not dynamic"));
                };
                write_dynamic(parcel, d)?;
            }
        }
        other => return Err(bad(format!("expected RemoteInput data types, got {other:?}"))),
    }
    Ok(())
}

fn read_typed_parcel_value(
    parcel: &mut Parcel,
    read: impl FnOnce(&mut Parcel) -> Result<Parcelable>,
) -> Result<Value> {
    if parcel.read_int32()? == 0 {
        Ok(Value::Parcelable(Parcelable::Null))
    } else {
        Ok(Value::Parcelable(read(parcel)?))
    }
}

fn write_typed_parcel_value(
    parcel: &mut Parcel,
    value: &Value,
    write: impl FnOnce(&mut Parcel, &Parcelable) -> Result<()>,
) -> Result<()> {
    match expect_parcelable(value)? {
        Parcelable::Null => {
            parcel.write_int32(0);
            Ok(())
        }
        p @ Parcelable::Ordered { .. } => {
            parcel.write_int32(1);
            write(parcel, p)
        }
        Parcelable::Fd(_) | Parcelable::Opaque { .. } => {
            Err(bad("typed parcelable is an fd or opaque"))
        }
    }
}

fn read_typed_uri(parcel: &mut Parcel) -> Result<Parcelable> {
    let kind = parcel.read_int32()?;
    match kind {
        URI_TYPE_NULL => Ok(Parcelable::ordered(URI_CLASS, vec![Value::Int(kind), Value::Str(None)])),
        URI_TYPE_STRING | URI_TYPE_OPAQUE | URI_TYPE_HIERARCHICAL => Ok(Parcelable::ordered(
            URI_CLASS,
            vec![Value::Int(kind), Value::Str(parcel.read_string8()?)],
        )),
        other => Err(bad(format!("unknown Uri type {other}"))),
    }
}

fn write_typed_uri(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    let fields = value
        .fields()
        .ok_or_else(|| bad("Uri payload is not ordered"))?;
    if value.class() != Some(URI_CLASS) || fields.len() != 2 {
        return Err(bad("expected an android.net.Uri payload"));
    }
    let kind = expect_int(&fields[0])?;
    parcel.write_int32(kind);
    match kind {
        URI_TYPE_NULL => Ok(()),
        URI_TYPE_STRING | URI_TYPE_OPAQUE | URI_TYPE_HIERARCHICAL => {
            Ok(parcel.write_string8_opt(expect_str(&fields[1])?)?)
        }
        other => Err(bad(format!("unknown Uri type {other}"))),
    }
}

fn read_remote_response(parcel: &mut Parcel) -> Result<Parcelable> {
    let binder = parcel.read_strong_binder()?;
    let fill_intent = if binder.is_some() {
        Value::Parcelable(Parcelable::Null)
    } else {
        read_typed_parcel_value(parcel, read_intent)?
    };
    let interaction_type = parcel.read_int32()?;
    let view_ids = parcel.read_int32_array()?;
    let element_names = read_wire_string_list(parcel)?;
    Ok(Parcelable::ordered(
        REMOTE_RESPONSE_CLASS,
        vec![
            Value::Binder(binder),
            fill_intent,
            Value::Int(interaction_type),
            Value::IntArray(view_ids),
            element_names,
        ],
    ))
}

fn write_remote_response(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    let fields = value
        .fields()
        .ok_or_else(|| bad("RemoteResponse is not ordered"))?;
    if value.class() != Some(REMOTE_RESPONSE_CLASS) || fields.len() != 5 {
        return Err(bad(format!("expected {REMOTE_RESPONSE_CLASS} with 5 fields")));
    }
    let binder = match &fields[0] {
        Value::Binder(b) => *b,
        _ => return Err(bad("RemoteResponse pending intent is not a binder")),
    };
    parcel.write_strong_binder_opt(binder);
    if binder.is_none() {
        write_typed_parcel_value(parcel, &fields[1], write_intent)?;
    }
    parcel.write_int32(expect_int(&fields[2])?);
    parcel.write_int32_array(expect_int_array(&fields[3])?)?;
    write_wire_string_list(parcel, &fields[4])?;
    Ok(())
}

fn read_remote_views_action(
    parcel: &mut Parcel,
    squash: &mut BTreeMap<usize, Parcelable>,
) -> Result<Parcelable> {
    let tag = parcel.read_int32()?;
    let mut values = vec![Value::Int(tag)];
    match tag {
        1 | 29 => {
            values.push(Value::Int(parcel.read_int32()?));
            values.push(Value::Parcelable(read_remote_response(parcel)?));
        }
        2 | 24 | 25 | 32 => {
            values.push(Value::Int(parcel.read_int32()?));
            values.push(Value::Str8(parcel.read_string8()?));
            let typ = parcel.read_int32()?;
            values.push(Value::Int(typ));
            if tag == 2 {
                let value = match typ {
                    1 => Value::Bool(parcel.read_bool()?),
                    2 => Value::Byte(parcel.read_byte()?),
                    3 | 4 | 8 | 17 => Value::Int(parcel.read_int32()?),
                    5 => Value::Long(parcel.read_int64()?),
                    6 => Value::Float(parcel.read_float()?),
                    7 => Value::Double(parcel.read_double()?),
                    9 => Value::Str8(parcel.read_string8()?),
                    10 => read_field(FieldOp::CharSequence, parcel)?,
                    11 => read_typed_parcel_value(parcel, read_typed_uri)?,
                    12 => read_typed_parcel_value(parcel, read_bitmap)?,
                    13 => Value::Bundle(read_bundle(parcel)?),
                    14 => read_typed_parcel_value(parcel, read_intent)?,
                    15 => {
                        if parcel.read_int32()? != 0 {
                            return Err(unsupported("android.content.res.ColorStateList"));
                        }
                        Value::Parcelable(Parcelable::Null)
                    }
                    16 => read_typed_parcel_value(parcel, read_icon)?,
                    other => {
                        return Err(ServiceError::UnsupportedParcelable {
                            class: format!("android.widget.RemoteViews (value type {other})"),
                        })
                    }
                };
                values.push(value);
            } else if tag == 24 || tag == 32 {
                values.push(Value::Int(parcel.read_int32()?));
                values.push(Value::Int(parcel.read_int32()?));
            } else {
                values.push(Value::Float(parcel.read_float()?));
                values.push(Value::Int(parcel.read_int32()?));
            }
        }
        3 => {
            values.push(Value::Int(parcel.read_int32()?));
            values.push(Value::Int(i32::from(parcel.read_bool()?)));
            values.push(Value::Int(parcel.read_int32()?));
            values.push(Value::Int(parcel.read_int32()?));
        }
        4 => {
            values.push(Value::Int(parcel.read_int32()?));
            values.push(Value::Int(parcel.read_int32()?));
            values.push(Value::Int(parcel.read_int32()?));
            values.push(Value::Parcelable(read_remote_views_inner(parcel, false, squash)?));
        }
        5 => {
            values.push(Value::Int(parcel.read_int32()?));
            values.push(Value::Bool(parcel.read_bool()?));
        }
        6 | 7 | 27 => {
            values.push(Value::Int(parcel.read_int32()?));
            values.push(Value::Int(parcel.read_int32()?));
        }
        8 => {
            values.push(Value::Int(parcel.read_int32()?));
            values.push(Value::Binder(parcel.read_strong_binder()?));
        }
        10 => {
            values.push(Value::Int(parcel.read_int32()?));
            values.push(read_typed_parcel_value(parcel, read_intent)?);
        }
        11 => {
            values.push(Value::Int(parcel.read_int32()?));
            values.push(Value::Int(i32::from(parcel.read_bool()?)));
            values.push(Value::Int(i32::from(parcel.read_bool()?)));
            let use_icons = matches!(values[3], Value::Int(1));
            if use_icons {
                for _ in 0..4 {
                    values.push(read_typed_parcel_value(parcel, read_icon)?);
                }
            } else {
                for _ in 0..4 {
                    values.push(Value::Int(parcel.read_int32()?));
                }
            }
        }
        12 => {
            values.push(Value::Int(parcel.read_int32()?));
            values.push(Value::Str8(parcel.read_string8()?));
            values.push(Value::Int(parcel.read_int32()?));
        }
        13 => {
            values.push(Value::Int(parcel.read_int32()?));
            values.push(Value::Int(parcel.read_int32()?));
            values.push(Value::Float(parcel.read_float()?));
        }
        14 => {
            for _ in 0..5 {
                values.push(Value::Int(parcel.read_int32()?));
            }
        }
        15 => {
            values.push(Value::Int(parcel.read_int32()?));
            values.push(Value::Int(parcel.read_int32()?));
            let n = parcel.read_int32()?;
            let mut items = Vec::new();
            for _ in 0..n.max(0) {
                if parcel.read_int32()? == 0 {
                    items.push(Value::Parcelable(Parcelable::Null));
                } else {
                    items.push(Value::Parcelable(read_remote_views_inner(parcel, false, squash)?));
                }
            }
            values.push(Value::List(Some(items)));
        }
        18 => {
            values.push(Value::Int(parcel.read_int32()?));
            let n = parcel.read_int32()?;
            let mut items = Vec::new();
            for _ in 0..n.max(0) {
                if parcel.read_int32()? == 0 {
                    items.push(Value::Parcelable(Parcelable::Null));
                } else {
                    items.push(Value::Parcelable(read_remote_input(parcel)?));
                }
            }
            values.push(Value::List(Some(items)));
        }
        19 => {
            for _ in 0..4 {
                values.push(Value::Int(parcel.read_int32()?));
            }
        }
        28 => {
            for _ in 0..3 {
                values.push(Value::Int(parcel.read_int32()?));
            }
        }
        20 => {
            values.push(Value::Int(parcel.read_int32()?));
        }
        21 => {
            values.push(Value::Int(parcel.read_int32()?));
            match parcel.read_string16()? {
                None => values.push(Value::Parcelable(Parcelable::Null)),
                Some(class) => {
                    return Err(ServiceError::UnsupportedParcelable {
                        class: format!("android.widget.RemoteViews (ColorStateList {class})"),
                    })
                }
            }
        }
        22 => {
            values.push(Value::Int(parcel.read_int32()?));
            values.push(Value::Int(parcel.read_int32()?));
            values.push(Value::Int(parcel.read_int32()?));
        }
        23 => {
            values.push(Value::Int(parcel.read_int32()?));
        }
        26 => {
            values.push(Value::Int(parcel.read_int32()?));
            values.push(Value::Bool(parcel.read_bool()?));
        }
        31 => {
            values.push(Value::Int(parcel.read_int32()?));
            let has_stable_ids = parcel.read_bool()?;
            let view_type_count = parcel.read_int32()?;
            let length = parcel.read_int32()?;
            let ids = parcel.read_int64_array()?;
            let attached = parcel.read_bool()?;
            let mut views = Vec::new();
            for i in 0..length.max(0) {
                let is_root = !attached && i == 0;
                views.push(Value::Parcelable(read_remote_views_inner(
                    parcel, is_root, squash,
                )?));
            }
            values.push(Value::Bool(has_stable_ids));
            values.push(Value::Int(view_type_count));
            values.push(Value::LongArray(ids));
            values.push(Value::Bool(attached));
            values.push(Value::List(Some(views)));
        }
        other => {
            return Err(ServiceError::UnsupportedParcelable {
                class: format!("android.widget.RemoteViews (action tag {other})"),
            })
        }
    }
    Ok(Parcelable::ordered(REMOTE_VIEWS_ACTION_CLASS, values))
}

fn write_remote_views_action(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    let fields = value
        .fields()
        .ok_or_else(|| bad("RemoteViews action is not ordered"))?;
    if value.class() != Some(REMOTE_VIEWS_ACTION_CLASS) {
        return Err(bad("expected a RemoteViews action"));
    }
    let tag = expect_int(fields.first().ok_or_else(|| bad("action without tag"))?)?;
    parcel.write_int32(tag);
    match tag {
        1 | 29 => {
            parcel.write_int32(expect_int(&fields[1])?);
            write_remote_response(parcel, expect_parcelable(&fields[2])?)?;
        }
        2 | 24 | 25 | 32 => {
            parcel.write_int32(expect_int(&fields[1])?);
            parcel.write_string8_opt(expect_str(&fields[2])?)?;
            let typ = expect_int(&fields[3])?;
            parcel.write_int32(typ);
            if tag == 2 {
                match typ {
                    1 => parcel.write_bool(expect_bool(&fields[4])?),
                    2 => parcel.write_byte(expect_byte(&fields[4])?),
                    3 | 4 | 8 | 17 => parcel.write_int32(expect_int(&fields[4])?),
                    5 => parcel.write_int64(expect_long(&fields[4])?),
                    6 => parcel.write_float(expect_float(&fields[4])?),
                    7 => parcel.write_double(expect_double(&fields[4])?),
                    9 => parcel.write_string8_opt(expect_str(&fields[4])?)?,
                    10 => write_field(FieldOp::CharSequence, parcel, &fields[4])?,
                    11 => write_typed_parcel_value(parcel, &fields[4], write_typed_uri)?,
                    12 => write_typed_parcel_value(parcel, &fields[4], write_bitmap)?,
                    13 => write_bundle(parcel, expect_bundle(&fields[4])?)?,
                    14 => write_typed_parcel_value(parcel, &fields[4], write_intent)?,
                    15 => {
                        if !matches!(expect_parcelable(&fields[4])?, Parcelable::Null) {
                            return Err(unsupported("android.content.res.ColorStateList"));
                        }
                        parcel.write_int32(0);
                    }
                    16 => write_typed_parcel_value(parcel, &fields[4], write_icon)?,
                    other => {
                        return Err(ServiceError::UnsupportedParcelable {
                            class: format!("android.widget.RemoteViews (value type {other})"),
                        })
                    }
                }
            } else if tag == 24 || tag == 32 {
                parcel.write_int32(expect_int(&fields[4])?);
                parcel.write_int32(expect_int(&fields[5])?);
            } else {
                parcel.write_float(expect_float(&fields[4])?);
                parcel.write_int32(expect_int(&fields[5])?);
            }
        }
        3 => {
            parcel.write_int32(expect_int(&fields[1])?);
            parcel.write_bool(expect_int(&fields[2])? != 0);
            parcel.write_int32(expect_int(&fields[3])?);
            parcel.write_int32(expect_int(&fields[4])?);
        }
        4 => {
            parcel.write_int32(expect_int(&fields[1])?);
            parcel.write_int32(expect_int(&fields[2])?);
            parcel.write_int32(expect_int(&fields[3])?);
            write_remote_views(parcel, expect_parcelable(&fields[4])?, false)?;
        }
        5 => {
            parcel.write_int32(expect_int(&fields[1])?);
            parcel.write_bool(expect_bool(&fields[2])?);
        }
        6 | 7 | 27 => {
            parcel.write_int32(expect_int(&fields[1])?);
            parcel.write_int32(expect_int(&fields[2])?);
        }
        8 => {
            parcel.write_int32(expect_int(&fields[1])?);
            let binder = match &fields[2] {
                Value::Binder(b) => *b,
                _ => return Err(bad("RemoteViews template has no binder")),
            };
            parcel.write_strong_binder_opt(binder);
        }
        10 => {
            parcel.write_int32(expect_int(&fields[1])?);
            write_typed_parcel_value(parcel, &fields[2], write_intent)?;
        }
        11 => {
            parcel.write_int32(expect_int(&fields[1])?);
            let is_relative = expect_int(&fields[2])? != 0;
            let use_icons = expect_int(&fields[3])? != 0;
            parcel.write_bool(is_relative);
            parcel.write_bool(use_icons);
            if use_icons {
                for item in &fields[4..8] {
                    write_typed_parcel_value(parcel, item, write_icon)?;
                }
            } else {
                for item in &fields[4..8] {
                    parcel.write_int32(expect_int(item)?);
                }
            }
        }
        12 => {
            parcel.write_int32(expect_int(&fields[1])?);
            parcel.write_string8_opt(expect_str(&fields[2])?)?;
            parcel.write_int32(expect_int(&fields[3])?);
        }
        13 => {
            parcel.write_int32(expect_int(&fields[1])?);
            parcel.write_int32(expect_int(&fields[2])?);
            parcel.write_float(expect_float(&fields[3])?);
        }
        14 => {
            for field in &fields[1..6] {
                parcel.write_int32(expect_int(field)?);
            }
        }
        15 => {
            parcel.write_int32(expect_int(&fields[1])?);
            parcel.write_int32(expect_int(&fields[2])?);
            match &fields[3] {
                Value::List(None) => parcel.write_int32(-1),
                Value::List(Some(items)) => {
                    parcel.write_int32(
                        i32::try_from(items.len()).map_err(|_| bad("RemoteViews list too large"))?,
                    );
                    for item in items {
                        write_typed_parcel_value(parcel, item, |p, v| {
                            write_remote_views(p, v, false)
                        })?;
                    }
                }
                other => return Err(bad(format!("expected RemoteViews list, got {other:?}"))),
            }
        }
        18 => {
            parcel.write_int32(expect_int(&fields[1])?);
            match &fields[2] {
                Value::List(None) => parcel.write_int32(-1),
                Value::List(Some(items)) => {
                    parcel.write_int32(
                        i32::try_from(items.len())
                            .map_err(|_| bad("RemoteViews inputs too large"))?,
                    );
                    for item in items {
                        write_typed_parcel_value(parcel, item, write_remote_input)?;
                    }
                }
                other => return Err(bad(format!("expected RemoteInput list, got {other:?}"))),
            }
        }
        19 => {
            for field in &fields[1..5] {
                parcel.write_int32(expect_int(field)?);
            }
        }
        28 => {
            for field in &fields[1..4] {
                parcel.write_int32(expect_int(field)?);
            }
        }
        20 => parcel.write_int32(expect_int(&fields[1])?),
        21 => {
            parcel.write_int32(expect_int(&fields[1])?);
            if !matches!(expect_parcelable(&fields[2])?, Parcelable::Null) {
                return Err(unsupported("android.content.res.ColorStateList"));
            }
            parcel.write_string16_opt(None)?;
        }
        22 => {
            parcel.write_int32(expect_int(&fields[1])?);
            parcel.write_int32(expect_int(&fields[2])?);
            parcel.write_int32(expect_int(&fields[3])?);
        }
        23 => parcel.write_int32(expect_int(&fields[1])?),
        26 => {
            parcel.write_int32(expect_int(&fields[1])?);
            parcel.write_bool(expect_bool(&fields[2])?);
        }
        31 => {
            parcel.write_int32(expect_int(&fields[1])?);
            parcel.write_bool(expect_bool(&fields[2])?);
            parcel.write_int32(expect_int(&fields[3])?);
            let ids = expect_long_array(&fields[4])?.unwrap_or(&[]);
            parcel.write_int32(i32::try_from(ids.len()).map_err(|_| bad("collection too large"))?);
            parcel.write_int64_array(Some(ids))?;
            let attached = expect_bool(&fields[5])?;
            parcel.write_bool(attached);
            match &fields[6] {
                Value::List(Some(views)) => {
                    for (i, view) in views.iter().enumerate() {
                        let is_root = !attached && i == 0;
                        write_remote_views(parcel, expect_parcelable(view)?, is_root)?;
                    }
                }
                other => return Err(bad(format!("expected collection views, got {other:?}"))),
            }
        }
        other => {
            return Err(ServiceError::UnsupportedParcelable {
                class: format!("android.widget.RemoteViews (action tag {other})"),
            })
        }
    }
    Ok(())
}

fn read_pending_host_update(parcel: &mut Parcel) -> Result<Parcelable> {
    let app_widget_id = parcel.read_int32()?;
    let update_type = parcel.read_int32()?;
    let mut values = vec![Value::Int(app_widget_id), Value::Int(update_type)];
    match update_type {
        0 | 1 => {
            let present = parcel.read_int32()?;
            if present != 0 {
                let class = if update_type == 0 {
                    REMOTE_VIEWS_CLASS
                } else {
                    APPWIDGET_PROVIDER_INFO_CLASS
                };
                values.push(Value::Parcelable(read_payload(class, parcel)?));
            } else {
                values.push(Value::Parcelable(Parcelable::Null));
            }
        }
        2 => values.push(Value::Int(parcel.read_int32()?)),
        3 => {}
        other => return Err(bad(format!("unknown PendingHostUpdate type {other}"))),
    }
    Ok(Parcelable::ordered(PENDING_HOST_UPDATE_CLASS, values))
}

fn write_pending_host_update(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    let Parcelable::Ordered { class, values } = value else {
        return Err(bad("PendingHostUpdate payload is not an ordered parcelable"));
    };
    if class != PENDING_HOST_UPDATE_CLASS || values.len() < 2 {
        return Err(bad("expected an android.appwidget.PendingHostUpdate payload"));
    }
    parcel.write_int32(expect_int(&values[0])?);
    let update_type = expect_int(&values[1])?;
    parcel.write_int32(update_type);
    match update_type {
        0 | 1 => {
            let payload = expect_parcelable(
                values
                    .get(2)
                    .ok_or_else(|| bad("PendingHostUpdate is missing its payload"))?,
            )?;
            let expected = if update_type == 0 {
                REMOTE_VIEWS_CLASS
            } else {
                APPWIDGET_PROVIDER_INFO_CLASS
            };
            match payload {
                Parcelable::Null => parcel.write_int32(0),
                Parcelable::Ordered { class, .. } if class == expected => {
                    parcel.write_int32(1);
                    write_payload(parcel, payload)?;
                }
                _ => return Err(bad("PendingHostUpdate payload has the wrong class")),
            }
        }
        2 => {
            let view_id = values
                .get(2)
                .ok_or_else(|| bad("PendingHostUpdate viewDataChanged needs a viewId"))?;
            parcel.write_int32(expect_int(view_id)?);
        }
        3 => {}
        other => return Err(bad(format!("unknown PendingHostUpdate type {other}"))),
    }
    Ok(())
}

fn read_remote_views_app_info(
    parcel: &mut Parcel,
    squash: &mut BTreeMap<usize, Parcelable>,
) -> Result<Parcelable> {
    let start = parcel.data_position();
    let marker = parcel.read_int32()?;
    if marker == 0 {
        parcel.set_data_position(start);
        let info = read_payload("android.content.pm.ApplicationInfo", parcel)?;
        squash.insert(start + 4, info.clone());
        return Ok(info);
    }
    let target = (parcel.data_position() as i64) - i64::from(marker);
    let target = usize::try_from(target).map_err(|_| bad("squashed ApplicationInfo offset"))?;
    squash
        .get(&target)
        .cloned()
        .ok_or_else(|| bad("squashed ApplicationInfo has no first record"))
}

fn read_remote_views(parcel: &mut Parcel, is_root: bool) -> Result<Parcelable> {
    let mut squash = BTreeMap::new();
    read_remote_views_inner(parcel, is_root, &mut squash)
}

fn read_remote_views_inner(
    parcel: &mut Parcel,
    is_root: bool,
    squash: &mut BTreeMap<usize, Parcelable>,
) -> Result<Parcelable> {
    let mode = parcel.read_int32()?;
    if mode != 0 {
        return Err(ServiceError::UnsupportedParcelable {
            class: format!("android.widget.RemoteViews (mode {mode})"),
        });
    }
    let bitmaps = if is_root {
        let count = parcel.read_int32()?;
        if count < 0 {
            Value::List(None)
        } else {
            let mut items = Vec::with_capacity((count as usize).min(parcel.remaining()));
            for _ in 0..count {
                items.push(read_typed_parcel_value(parcel, read_bitmap)?);
            }
            Value::List(Some(items))
        }
    } else {
        Value::List(Some(Vec::new()))
    };
    let app_info = Value::Parcelable(read_remote_views_app_info(parcel, squash)?);
    let ideal_present = parcel.read_int32()? != 0;
    let ideal = if ideal_present {
        Value::Cond {
            present: true,
            values: vec![
                Value::Float(parcel.read_float()?),
                Value::Float(parcel.read_float()?),
            ],
        }
    } else {
        Value::Cond {
            present: false,
            values: Vec::new(),
        }
    };
    let layout_id = parcel.read_int32()?;
    let view_id = parcel.read_int32()?;
    let light_layout_id = parcel.read_int32()?;
    let action_count = parcel.read_int32()?;
    let mut actions = Vec::new();
    for _ in 0..action_count.max(0) {
        actions.push(Value::Parcelable(read_remote_views_action(parcel, squash)?));
    }
    let apply_flags = parcel.read_int32()?;
    let provider_instance_id = parcel.read_int64()?;
    Ok(Parcelable::ordered(
        REMOTE_VIEWS_CLASS,
        vec![
            bitmaps,
            app_info,
            ideal,
            Value::Int(layout_id),
            Value::Int(view_id),
            Value::Int(light_layout_id),
            Value::List(Some(actions)),
            Value::Int(apply_flags),
            Value::Long(provider_instance_id),
        ],
    ))
}

fn write_remote_views(parcel: &mut Parcel, value: &Parcelable, is_root: bool) -> Result<()> {
    let Parcelable::Ordered { class, values } = value else {
        return Err(bad("RemoteViews payload is not an ordered parcelable"));
    };
    if class != REMOTE_VIEWS_CLASS || values.len() != 9 {
        return Err(bad(format!("expected {REMOTE_VIEWS_CLASS} with 9 fields")));
    }
    parcel.write_int32(0);
    if is_root {
        match &values[0] {
            Value::List(None) => parcel.write_int32(-1),
            Value::List(Some(items)) => {
                parcel.write_int32(
                    i32::try_from(items.len()).map_err(|_| bad("bitmap cache too large"))?,
                );
                for item in items {
                    write_typed_parcel_value(parcel, item, write_bitmap)?;
                }
            }
            other => return Err(bad(format!("expected bitmap cache, got {other:?}"))),
        }
    }
    write_payload(parcel, expect_parcelable(&values[1])?)?;
    match &values[2] {
        Value::Cond { present: false, .. } => parcel.write_int32(0),
        Value::Cond {
            present: true,
            values: size,
        } if size.len() == 2 => {
            parcel.write_int32(1);
            parcel.write_float(expect_float(&size[0])?);
            parcel.write_float(expect_float(&size[1])?);
        }
        other => return Err(bad(format!("expected RemoteViews ideal size, got {other:?}"))),
    }
    parcel.write_int32(expect_int(&values[3])?);
    parcel.write_int32(expect_int(&values[4])?);
    parcel.write_int32(expect_int(&values[5])?);
    match &values[6] {
        Value::List(None) => parcel.write_int32(0),
        Value::List(Some(actions)) => {
            parcel.write_int32(
                i32::try_from(actions.len()).map_err(|_| bad("RemoteViews actions too large"))?,
            );
            for action in actions {
                write_remote_views_action(parcel, expect_parcelable(action)?)?;
            }
        }
        other => return Err(bad(format!("expected RemoteViews actions, got {other:?}"))),
    }
    parcel.write_int32(expect_int(&values[7])?);
    parcel.write_int64(expect_long(&values[8])?);
    Ok(())
}

fn read_clip_parcelable(parcel: &mut Parcel) -> Result<Parcelable> {
    let label = read_field(FieldOp::CharSequence, parcel)?;
    let mimes = read_wire_string_list(parcel)?;
    let extras = Value::Bundle(read_bundle(parcel)?);
    let timestamp = Value::Long(parcel.read_int64()?);
    let styled = Value::Bool(parcel.read_bool()?);
    let classification = Value::Int(parcel.read_int32()?);
    let confidences = Value::Bundle(read_bundle(parcel)?);
    let icon = read_typed_parcel_value(parcel, read_bitmap)?;
    let item_count = parcel.read_int32()?;
    let mut items = Vec::new();
    for _ in 0..item_count.max(0) {
        let text = read_field(FieldOp::CharSequence, parcel)?;
        let html = Value::Str8(parcel.read_string8()?);
        let intent = read_typed_parcel_value(parcel, read_intent)?;
        let uri = read_typed_parcel_value(parcel, read_typed_uri)?;
        for _ in 0..2 {
            if parcel.read_int32()? != 0 {
                return Err(ServiceError::UnsupportedParcelable {
                    class: "android.content.ClipData (item payload)".into(),
                });
            }
        }
        items.push(Value::Parcelable(Parcelable::ordered(
            CLIP_ITEM_CLASS,
            vec![text, html, intent, uri],
        )));
    }
    Ok(Parcelable::ordered(
        CLIP_DATA_PARCEL_CLASS,
        vec![
            label,
            mimes,
            extras,
            timestamp,
            styled,
            classification,
            confidences,
            icon,
            Value::List(Some(items)),
        ],
    ))
}

fn write_clip_parcelable(parcel: &mut Parcel, value: &Parcelable) -> Result<()> {
    let Parcelable::Ordered { class, values } = value else {
        return Err(bad("ClipData payload is not an ordered parcelable"));
    };
    if class != CLIP_DATA_PARCEL_CLASS || values.len() != 9 {
        return Err(bad(format!("expected {CLIP_DATA_PARCEL_CLASS} with 9 fields")));
    }
    write_field(FieldOp::CharSequence, parcel, &values[0])?;
    write_wire_string_list(parcel, &values[1])?;
    write_bundle(parcel, expect_bundle(&values[2])?)?;
    parcel.write_int64(expect_long(&values[3])?);
    parcel.write_bool(expect_bool(&values[4])?);
    parcel.write_int32(expect_int(&values[5])?);
    write_bundle(parcel, expect_bundle(&values[6])?)?;
    write_typed_parcel_value(parcel, &values[7], write_bitmap)?;
    match &values[8] {
        Value::List(Some(items)) => {
            parcel.write_int32(
                i32::try_from(items.len()).map_err(|_| bad("ClipData items too large"))?,
            );
            for item in items {
                let item = expect_parcelable(item)?;
                let fields = item
                    .fields()
                    .ok_or_else(|| bad("ClipData item is not ordered"))?;
                if item.class() != Some(CLIP_ITEM_CLASS) || fields.len() != 4 {
                    return Err(bad("expected a ClipData item"));
                }
                write_field(FieldOp::CharSequence, parcel, &fields[0])?;
                parcel.write_string8_opt(expect_str(&fields[1])?)?;
                write_typed_parcel_value(parcel, &fields[2], write_intent)?;
                write_typed_parcel_value(parcel, &fields[3], write_typed_uri)?;
                parcel.write_int32(0);
                parcel.write_int32(0);
            }
        }
        _ => return Err(bad("ClipData items must be a list")),
    }
    Ok(())
}

pub fn remote_input_results_clip(result_key: &str, text: &str) -> Parcelable {
    let mut results = crate::value::Bundle::new();
    results.put(result_key, Value::Str(Some(text.to_string())));
    let mut extras = std::collections::BTreeMap::new();
    extras.insert(
        "android.remoteinput.resultsData".to_string(),
        crate::ams::Extra::Bundle(results),
    );
    let clip_intent = crate::ams::IntentFacts {
        extras,
        ..crate::ams::IntentFacts::default()
    }
    .to_parcelable();
    let item = Parcelable::ordered(
        CLIP_ITEM_CLASS,
        vec![
            Value::Str(None),
            Value::Str8(None),
            Value::Parcelable(clip_intent),
            Value::Parcelable(Parcelable::Null),
        ],
    );
    Parcelable::ordered(
        CLIP_DATA_PARCEL_CLASS,
        vec![
            Value::Str(Some("android.remoteinput.results".to_string())),
            Value::StringList(Some(vec![Some("text/vnd.android.intent".to_string())])),
            Value::Bundle(None),
            Value::Long(0),
            Value::Bool(false),
            Value::Int(0),
            Value::Bundle(Some(crate::value::Bundle::new())),
            Value::Parcelable(Parcelable::Null),
            Value::List(Some(vec![Value::Parcelable(item)])),
        ],
    )
}

pub const RECENT_TASK_INFO_CLASS: &str = "android.app.ActivityManager$RecentTaskInfo";

/// `android.app.ActivityManager$RunningTaskInfo`: `RunningTaskInfo.writeToParcel`
/// writes its own `id` int, then `TaskInfo.writeToParcel` (the same 45 fields
/// as the tail of [`RECENT_TASK_INFO_FIELDS`], `ActivityManager.java:2743`).
pub const RUNNING_TASK_INFO_CLASS: &str = "android.app.ActivityManager$RunningTaskInfo";

const RECENT_TASK_INFO_FIELDS: &[FieldOp] = &[
    FieldOp::Int,
    FieldOp::Int,
    FieldOp::ValueList,
    FieldOp::Typed("android.graphics.Point"),
    FieldOp::Typed("android.graphics.Rect"),
    FieldOp::Typed("android.graphics.Point"),
    FieldOp::Int,
    FieldOp::Int,
    FieldOp::Int,
    FieldOp::Bool,
    FieldOp::Typed("android.content.Intent"),
    FieldOp::StaticComponentName,
    FieldOp::StaticComponentName,
    FieldOp::StaticComponentName,
    FieldOp::StaticComponentName,
    FieldOp::Int,
    FieldOp::Long,
    FieldOp::Typed("android.app.ActivityManager$TaskDescription"),
    FieldOp::Bool,
    FieldOp::Int,
    FieldOp::Nested("android.content.res.Configuration"),
    FieldOp::Binder,
    FieldOp::Int,
    FieldOp::Typed("android.app.PictureInPictureParams"),
    FieldOp::Bool,
    FieldOp::Int,
    FieldOp::Int,
    FieldOp::Typed("android.graphics.Rect"),
    FieldOp::Typed("android.content.pm.ActivityInfo"),
    FieldOp::Bool,
    FieldOp::Int,
    FieldOp::Int,
    FieldOp::Int,
    FieldOp::ValueList,
    FieldOp::Typed("android.graphics.Point"),
    FieldOp::Int,
    FieldOp::Bool,
    FieldOp::Bool,
    FieldOp::Bool,
    FieldOp::Bool,
    FieldOp::Bool,
    FieldOp::Bool,
    FieldOp::Typed("android.content.LocusId"),
    FieldOp::Int,
    FieldOp::Int,
    FieldOp::Bool,
    FieldOp::Bool,
    FieldOp::Int,
    FieldOp::Int,
    FieldOp::Int,
    FieldOp::Int,
];

fn read_cutout(parcel: &mut Parcel) -> Result<Value> {
    let variant = parcel.read_int32()?;
    let mut values = vec![Value::Int(variant)];
    match variant {
        -1 | 0 => {}
        1 => {
            values.push(read_typed_class(parcel, "android.graphics.Rect")?); // safeInsets
            let n = parcel.read_int32()?; // writeTypedArray(mBounds.getRects())
            if n < 0 {
                values.push(Value::List(None));
            } else {
                let n = n as usize;
                // The image's `readCutoutFromParcel` reads into a **fixed**
                // `Rect[4]` via `Parcel.readTypedArray(T[] val, Creator)`, which
                // throws `RuntimeException("bad array lengths")` when the wire
                // count differs. Reject it the same way instead of decoding a
                // shape the framework cannot read.
                if n != CUTOUT_BOUNDS_LEN {
                    return Err(bad(format!(
                        "DisplayCutout bounds: the image reads Rect[{}], the parcel has {n} \
                         (Parcel.readTypedArray throws 'bad array lengths')",
                        CUTOUT_BOUNDS_LEN
                    )));
                }
                if n > parcel.remaining() {
                    return Err(ParcelError::BadLength {
                        len: n,
                        max: parcel.remaining(),
                    }
                    .into());
                }
                let mut rects = Vec::with_capacity(n);
                for _ in 0..n {
                    rects.push(read_typed_class(parcel, "android.graphics.Rect")?);
                }
                values.push(Value::List(Some(rects)));
            }
            values.push(read_typed_class(parcel, "android.graphics.Insets")?); // waterfallInsets
            values.push(Value::Int(parcel.read_int32()?)); // displayWidth
            values.push(Value::Int(parcel.read_int32()?)); // displayHeight
            values.push(Value::Int(parcel.read_int32()?)); // physicalDisplayWidth
            values.push(Value::Int(parcel.read_int32()?)); // physicalDisplayHeight
            values.push(Value::Float(parcel.read_float()?)); // density
            values.push(Value::Str(parcel.read_string16()?)); // cutoutSpec
            values.push(Value::Int(parcel.read_int32()?)); // rotation
            values.push(Value::Float(parcel.read_float()?)); // scale
            values.push(Value::Float(parcel.read_float()?)); // physicalPixelDisplaySizeRatio
        }
        other => return Err(bad(format!("unmodelled DisplayCutout variant {other}"))),
    }
    Ok(Value::Parcelable(Parcelable::ordered(
        DISPLAY_CUTOUT_CLASS,
        values,
    )))
}

fn write_cutout(parcel: &mut Parcel, value: &Value) -> Result<()> {
    let p = expect_parcelable(value)?;
    let fields = p
        .fields()
        .ok_or_else(|| bad("DisplayCutout must be an ordered parcelable"))?;
    let variant = fields
        .first()
        .and_then(Value::as_int)
        .ok_or_else(|| bad("DisplayCutout variant"))?;
    parcel.write_int32(variant);
    if variant == -1 || variant == 0 {
        return Ok(());
    }
    if variant != 1 {
        return Err(bad(format!("unmodelled DisplayCutout variant {variant}")));
    }
    if fields.len() != 13 {
        return Err(bad(format!(
            "DisplayCutout variant 1 expects 13 fields, got {}",
            fields.len()
        )));
    }
    write_typed_value(parcel, &fields[1])?; // safeInsets
    match &fields[2] {
        Value::Skipped | Value::List(None) => parcel.write_int32(-1),
        Value::List(Some(items)) => {
            parcel.write_int32(
                i32::try_from(items.len()).map_err(|_| bad("cutout bounds too large"))?,
            );
            for item in items {
                write_typed_value(parcel, item)?;
            }
        }
        other => return Err(bad(format!("expected cutout bounds, got {other:?}"))),
    }
    write_typed_value(parcel, &fields[3])?; // waterfallInsets
    parcel.write_int32(expect_int(&fields[4])?); // displayWidth
    parcel.write_int32(expect_int(&fields[5])?); // displayHeight
    parcel.write_int32(expect_int(&fields[6])?); // physicalDisplayWidth
    parcel.write_int32(expect_int(&fields[7])?); // physicalDisplayHeight
    parcel.write_float(expect_float(&fields[8])?); // density
    parcel.write_string16_opt(expect_str(&fields[9])?)?; // cutoutSpec
    parcel.write_int32(expect_int(&fields[10])?); // rotation
    parcel.write_float(expect_float(&fields[11])?); // scale
    parcel.write_float(expect_float(&fields[12])?); // physicalPixelDisplaySizeRatio
    Ok(())
}

// ---------------------------------------------------------------------------
// DEX verification oracle
// ---------------------------------------------------------------------------

/// The `Parcel.write*` names a `writeToParcel` method calls, in order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScannedWrite {
    /// `Parcel.write*` method names (`writeInt`, `writeString8`, ...).
    pub calls: Vec<String>,
    /// Set when a non-`Parcel` delegate was seen (`super.writeToParcel`, ...).
    pub delegates: Vec<String>,
}

/// A tiny pull helper so callers do not have to depend on `raydo-dex` directly.
pub struct Scanner;

impl Scanner {
    /// Scan one class's `writeToParcel` from one DEX directory.
    pub fn write_to_parcel(
        dex_dir: &std::path::Path,
        class: &str,
    ) -> std::result::Result<ScannedWrite, String> {
        scan::DexSet::load_dirs(&[dex_dir.to_path_buf()]).write_to_parcel(class)
    }

    /// Scan one class's `writeToParcel` across every boot-classpath DEX
    /// directory of the image, in classpath order.
    ///
    /// This is the oracle the test uses. Scanning a single `dex/framework`
    /// directory let a whole class of wrong field lists hide: a spec whose
    /// class lives in another boot jar (`android.net.*` in
    /// `framework-connectivity`, `android.*` in the apex jars) was skipped as
    /// "class not found" and stayed `Verification::Full` without ever being
    /// checked.
    pub fn write_to_parcel_boot(class: &str) -> std::result::Result<ScannedWrite, String> {
        boot_scanner()
            .ok_or_else(|| "boot DEX cache unavailable (run from the repo root)".to_string())?
            .write_to_parcel(class)
    }

    /// Scan one class's `writeToParcel` across the given DEX directories, in
    /// the order given.
    pub fn write_to_parcel_in(
        dirs: &[std::path::PathBuf],
        class: &str,
    ) -> std::result::Result<ScannedWrite, String> {
        scan::DexSet::load_dirs(dirs).write_to_parcel(class)
    }
}

/// Every DEX directory of the image's boot classpath, in classpath order.
///
/// `.cache/boot/android-34/dex/<jar-stem>/classes*.dex` is the image's own
/// expansion of each boot-classpath jar. The set is the union of
/// `BOOTCLASSPATH`, `SYSTEMSERVERCLASSPATH` and the other jars the image ships
/// under `dex/`: a spec must not be able to hide in a jar that is on the
/// classpath but not scanned, nor in one the image ships without listing.
#[must_use]
pub fn boot_classpath_dex_dirs() -> Option<Vec<std::path::PathBuf>> {
    let root = crate::workspace_path(".cache/boot/android-34")?;
    let dex_root = root.join("dex");
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    let mut listed: Vec<String> = Vec::new();
    for name in ["BOOTCLASSPATH", "SYSTEMSERVERCLASSPATH"] {
        let Ok(text) = std::fs::read_to_string(root.join(name)) else {
            continue;
        };
        for entry in text.trim().split(':') {
            let stem = entry.trim().trim_end_matches(".jar");
            if stem.is_empty() {
                continue;
            }
            listed.push(stem.to_string());
        }
    }
    for stem in listed {
        let dir = dex_root.join(&stem);
        if dir.is_dir() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    // The image ships more dex directories than the two classpath variables
    // list; include them all so no shipped jar is a blind spot.
    let mut rest: Vec<std::path::PathBuf> = std::fs::read_dir(&dex_root)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir() && !dirs.contains(p))
        .collect();
    rest.sort();
    dirs.extend(rest);
    Some(dirs)
}

/// Lazily loaded, all boot-classpath DEX files of the image.
fn boot_scanner() -> Option<&'static scan::DexSet> {
    static BOOT_SCAN: OnceLock<Option<scan::DexSet>> = OnceLock::new();
    BOOT_SCAN
        .get_or_init(|| {
            let dirs = boot_classpath_dex_dirs()?;
            Some(scan::DexSet::load_dirs(&dirs))
        })
        .as_ref()
}

/// Lazily cached boot DEX, used by [`verify_prefix`] tests.
static BOOT_DEX: OnceLock<Option<Vec<raydo_dex::DexFile>>> = OnceLock::new();

/// Load every boot-classpath DEX file of the image if present.
///
/// The `dex/framework`-only version of this helper is what made the
/// `android.net` codecs unverifiable; it now returns the same set
/// [`boot_classpath_dex_dirs`] describes.
#[must_use]
pub fn boot_dex() -> Option<&'static [raydo_dex::DexFile]> {
    BOOT_DEX
        .get_or_init(|| {
            let dirs = boot_classpath_dex_dirs()?;
            let mut out = Vec::new();
            for dir in dirs {
                let mut paths: Vec<_> = std::fs::read_dir(&dir)
                    .ok()?
                    .filter_map(|e| e.ok())
                    .map(|e| e.path())
                    .filter(|p| p.extension().map(|x| x == "dex").unwrap_or(false))
                    .collect();
                paths.sort();
                for p in paths {
                    let bytes = std::fs::read(p).ok()?;
                    if let Ok(dex) = raydo_dex::DexFile::parse(bytes) {
                        out.push(dex);
                    }
                }
            }
            Some(out)
        })
        .as_deref()
}

/// Verify that a spec's field kinds are a prefix of the real method.
///
/// Returns `(matched, real_len)`.
#[must_use]
pub fn verify_prefix(spec: &ParcelableSpec, scanned: &ScannedWrite) -> (usize, usize) {
    let v = verify(spec, scanned);
    (v.matched_calls, v.real_calls)
}

fn field_matches(field: FieldOp, call: &str) -> bool {
    match field {
        FieldOp::BoolCond(_) => call == "writeBoolean",
        FieldOp::SizedBlob => call == "writeInt",
        FieldOp::Int => call == "writeInt",
        FieldOp::Long => call == "writeLong",
        FieldOp::Float => call == "writeFloat",
        FieldOp::Double => call == "writeDouble",
        FieldOp::Bool => call == "writeBoolean",
        FieldOp::Byte => call == "writeByte",
        FieldOp::Char => call == "writeChar",
        FieldOp::Str16 => call == "writeString" || call == "writeString16",
        // The scanner records `TextUtils.writeToParcel` as a single
        // `writeString` op, so a `CharSequence` field matches that one call
        // even though the wire form is `int + writeString8`. `Parcel
        // .writeCharSequence` is that same call one level up
        // (`Parcel.java`: `writeCharSequence` -> `TextUtils.writeToParcel`), and
        // the API-34 image's own dex records it under its own name
        // (`AccessibilityWindowAttributes.writeToParcel` = `writeCharSequence`,
        // `writeParcelable`), so both names are the one op.
        FieldOp::CharSequence => call == "writeString" || call == "writeCharSequence",
        FieldOp::Str8 => call == "writeString8",
        FieldOp::StringArray => call == "writeStringArray",
        // `writeString8Array` and `writeStringArray` are different wire
        // encodings; accepting either for both is how the pm codecs stayed
        // wrong while the DEX oracle passed.
        FieldOp::String8Array => call == "writeString8Array",
        // `Parcel.writeStringList` is a distinct call in a DEX scan, but the
        // bytes it writes are the `writeStringArray` shape (count + String16s).
        FieldOp::StringList => call == "writeStringList",
        FieldOp::IntArray => call == "writeIntArray",
        FieldOp::LongArray => call == "writeLongArray",
        FieldOp::FloatArray => call == "writeFloatArray",
        FieldOp::ByteArray | FieldOp::Address => call == "writeByteArray",
        FieldOp::SparseArray => call == "writeSparseArray",
        FieldOp::Named(_) | FieldOp::IgnoredNamed(_) => call == "writeParcelable",
        FieldOp::Typed(_) | FieldOp::IgnoredTyped(_) => call == "writeTypedObject",
        FieldOp::Bundle => call == "writeBundle",
        FieldOp::Fd => call == "writeFileDescriptor",
        FieldOp::Binder => call == "writeStrongBinder",
        FieldOp::TypedArray(_) => call == "writeTypedArray",
        FieldOp::Nested(_) => call == "writeParcelable",
        FieldOp::ParcelableList(_) | FieldOp::OptParcelableList(_) => call == "writeParcelableList",
        FieldOp::Dynamic => call == "writeValue",
        FieldOp::PersistableBundle => {
            // `Parcel.writePersistableBundle`, or a direct nested
            // `PersistableBundle.writeToParcel` call (which the scanner records
            // as `writeParcelable`, e.g. `IntentFilter.mExtras`).
            call == "writePersistableBundle" || call == "writeParcelable"
        }
        FieldOp::TypedList(_) => call == "writeTypedList",
        FieldOp::Interface => call == "writeStrongInterface",
        // The presence marker is a `writeInt`; the branch body is invisible to a
        // linear scanner, so only the marker can be verified.
        FieldOp::Cond(_) | FieldOp::ComponentUnion => call == "writeInt",
        FieldOp::ByteCond(_) => call == "writeByte",
        FieldOp::BoolCond(_) => call == "writeBoolean",
        FieldOp::CountedTyped(_) => call == "writeInt",
        // `DisplayCutout$ParcelableWrapper.writeCutoutToParcel` is a static
        // helper, which the scanner records as a nested `writeToParcel` call.
        FieldOp::ArraySet => call == "writeArraySet",
        FieldOp::Icon => call == "writeParcelable",
        FieldOp::StaticComponentName => call == "writeString" || call == "writeParcelable",
        FieldOp::Cutout => call == "writeParcelable",
        FieldOp::CountedNested(_) | FieldOp::Counted(_) => call == "writeInt",
        FieldOp::ValueList => call == "writeList",
        // No Java `writeToParcel` call emits these bytes (the peer's native
        // reader consumes them), so a DEX scan cannot verify them.
        FieldOp::Raw => false,
        FieldOp::Unsupported(_) => false,
    }
}

/// Outcome of verifying a spec against a scanned `writeToParcel`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Verify {
    /// Number of real `Parcel.write*` calls the spec consumed.
    pub matched_calls: usize,
    /// Number of real calls in the scanned method (after branch collapse).
    pub real_calls: usize,
    /// True when every spec field was consumed (no unconsumed field).
    pub all_fields: bool,
}

impl Verify {
    /// True when the spec accounts for every real call and has no spare field.
    #[must_use]
    pub fn is_full(&self) -> bool {
        self.all_fields && self.matched_calls == self.real_calls
    }
}

/// Number of calls `field` consumes from `calls` (0 when it does not match).
fn field_consumes(field: FieldOp, calls: &[String]) -> usize {
    let Some(first) = calls.first() else {
        return 0;
    };
    // The DEX scan collapses `ResolveInfo`'s three component branches to one
    // marker + nested write, the shape the former single-branch `Cond` had.
    let field = match field {
        FieldOp::ComponentUnion => {
            FieldOp::Cond(&[FieldOp::Nested("android.content.pm.ActivityInfo")])
        }
        other => other,
    };
    match field {
        FieldOp::BoolCond(inner) => {
            if first != "writeBoolean" {
                return 0;
            }
            let mut n = 1;
            for f in inner {
                let c = field_consumes(*f, &calls[n..]);
                if c == 0 {
                    return n;
                }
                n += c;
            }
            n
        }
        FieldOp::Cond(inner) => {
            if first != "writeInt" {
                return 0;
            }
            let mut n = 1;
            for f in inner {
                let c = field_consumes(*f, &calls[n..]);
                if c == 0 {
                    return n;
                }
                n += c;
            }
            n
        }
        FieldOp::ByteCond(inner) => {
            if first != "writeByte" {
                return 0;
            }
            let mut n = 1;
            for f in inner {
                let c = field_consumes(*f, &calls[n..]);
                if c == 0 {
                    return n;
                }
                n += c;
            }
            n
        }
        FieldOp::BoolCond(inner) => {
            if first != "writeBoolean" {
                return 0;
            }
            let mut n = 1;
            for f in inner {
                let c = field_consumes(*f, &calls[n..]);
                if c == 0 {
                    return n;
                }
                n += c;
            }
            n
        }
        FieldOp::OptParcelableList(_) => {
            if first != "writeInt" {
                return 0;
            }
            match calls.get(1).map(String::as_str) {
                Some("writeParcelableList") => 2,
                _ => 1,
            }
        }
        FieldOp::CountedTyped(_) => {
            if first != "writeInt" {
                return 0;
            }
            match calls.get(1).map(String::as_str) {
                Some("writeTypedObject") => 2,
                _ => 1,
            }
        }
        FieldOp::SizedBlob => {
            if first != "writeInt" {
                return 0;
            }
            // `writeInt(size)` + `appendFrom(parcel, 0, size)`.
            match calls.get(1).map(String::as_str) {
                Some("appendFrom") => 2,
                _ => 1,
            }
        }
        FieldOp::StaticComponentName => usize::from(first == "writeString" || first == "writeParcelable"),
        FieldOp::Address => {
            if first != "writeByteArray" {
                return 0;
            }
            // The collapsed IPv6 arm: `writeBoolean` + `writeInt`.
            let mut n = 1;
            if calls.get(1).map(String::as_str) == Some("writeBoolean")
                && calls.get(2).map(String::as_str) == Some("writeInt")
            {
                n += 2;
            }
            n
        }
        FieldOp::Counted(inner) => {
            if first != "writeInt" {
                return 0;
            }
            // The scanner collapses the element loop to one body pass, so a
            // body that does not follow the count is the empty-list case.
            let mut n = 1;
            for f in inner {
                let c = field_consumes(*f, &calls[n..]);
                if c == 0 {
                    return 1;
                }
                n += c;
            }
            n
        }
        FieldOp::CountedNested(_) => match first.as_str() {
            "writeInt" => match calls.get(1).map(String::as_str) {
                Some("writeParcelable") => 2,
                _ => 1,
            },
            // The scanner collapses the loop and drops the explicit
            // `writeInt(supportedModes.length)` before the body, so the first
            // surviving call is the element's nested `writeToParcel`.
            "writeParcelable" => 1,
            _ => 0,
        },
        _ => usize::from(field_matches(field, first)),
    }
}

/// Verify a spec against a scanned `writeToParcel`.
#[must_use]
pub fn verify(spec: &ParcelableSpec, scanned: &ScannedWrite) -> Verify {
    let mut matched_calls = 0;
    let mut all_fields = true;
    for field in spec.fields {
        let consumed = field_consumes(*field, &scanned.calls[matched_calls..]);
        if consumed == 0 {
            all_fields = false;
            break;
        }
        matched_calls += consumed;
    }
    Verify {
        matched_calls,
        real_calls: scanned.calls.len(),
        all_fields,
    }
}

/// Compact class-name-only description used by `results/services`.
#[must_use]
pub fn codec_table() -> Vec<(&'static str, usize, &'static str)> {
    SPECS
        .iter()
        .map(|s| {
            let v = match s.verification {
                Verification::Full => "full",
                Verification::Prefix => "prefix",
                Verification::Curated => "curated",
            };
            (s.class, s.fields.len(), v)
        })
        .collect()
}

/// The scanner implementation (kept here so the crate has no `raydo-dex` leak).
///
/// A scan is *method-level*, not file-level: the parser loads every DEX file of
/// the image's boot classpath once, then finds a class wherever it lives. That
/// is what makes `android.net.NetworkCapabilities` (in `framework-connectivity`)
/// and every apex jar reachable by the same oracle as `dex/framework`.
pub mod scan {
    use raydo_dex::decode::{decode, payload_kind, payload_len};
    use raydo_dex::{ClassDef, DexFile};

    use super::ScannedWrite;

    /// Every `.dex` file of a set of boot DEX directories, in load order.
    pub struct DexSet {
        files: Vec<DexFile>,
    }

    impl DexSet {
        /// Load the `.dex` files of `dirs`, in the order given.
        #[must_use]
        pub fn load_dirs(dirs: &[std::path::PathBuf]) -> Self {
            let mut files = Vec::new();
            for dir in dirs {
                let mut paths: Vec<_> = std::fs::read_dir(dir)
                    .into_iter()
                    .flatten()
                    .filter_map(|e| e.ok())
                    .map(|e| e.path())
                    .filter(|p| p.extension().map(|x| x == "dex").unwrap_or(false))
                    .collect();
                paths.sort();
                for path in paths {
                    let Ok(bytes) = std::fs::read(&path) else {
                        continue;
                    };
                    if let Ok(dex) = DexFile::parse(bytes) {
                        files.push(dex);
                    }
                }
            }
            Self { files }
        }

        /// Number of loaded DEX files (evidence for tests and the audit).
        #[must_use]
        pub fn len(&self) -> usize {
            self.files.len()
        }

        /// True when no DEX file could be loaded.
        #[must_use]
        pub fn is_empty(&self) -> bool {
            self.files.is_empty()
        }

        /// The first DEX file that defines `desc`, and its class definition.
        fn find_class(&self, desc: &str) -> Option<(&DexFile, &ClassDef)> {
            for dex in &self.files {
                if let Some(def) = dex.find_class(desc) {
                    return Some((dex, def));
                }
            }
            None
        }

        /// Scan `class`'s `writeToParcel` from this DEX set.
        pub fn write_to_parcel(&self, class: &str) -> Result<ScannedWrite, String> {
            let desc = format!("L{};", class.replace('.', "/"));
            let Some((dex, def)) = self.find_class(&desc) else {
                return Err(format!("class not found: {class}"));
            };
            scan_class(self, dex, def)
        }
    }

    /// Control-flow terminator of a scanned region.
    #[derive(Clone, Copy)]
    enum Term {
        /// The region fell through to its `stop` (or the end of the method).
        Fall,
        /// The region ended in an unconditional `goto` to this target.
        Goto(usize),
    }

    fn scan_class(set: &DexSet, dex: &DexFile, def: &ClassDef) -> Result<ScannedWrite, String> {
        let mut out = ScannedWrite::default();
        let desc = dex
            .class_descriptor(def)
            .map_err(|e| e.to_string())?
            .to_string();
        let mut stack = Vec::new();
        scan_method(set, &desc, "writeToParcel", &mut stack, &mut out)?;
        if out.calls.is_empty() {
            return Err("no writeToParcel".into());
        }
        Ok(out)
    }

    /// Scan `class_desc`'s `method`, appending the `Parcel.write*` calls in
    /// execution order. `invoke-super` and direct nested `writeToParcel` calls
    /// are spliced in so the op list is the full inherited field order.
    fn scan_method(
        set: &DexSet,
        class_desc: &str,
        method: &str,
        stack: &mut Vec<String>,
        out: &mut ScannedWrite,
    ) -> Result<(), String> {
        // A stack, not a "seen" set: the same helper is legitimately called at
        // several positions in one writer (`LinkProperties.writeAddresses` three
        // times, `writeAddress` four times), while a recursive
        // `writeToParcel` chain must still terminate.
        let key = format!("{class_desc}->{method}");
        if stack.iter().any(|k| k == &key) {
            return Ok(());
        }
        stack.push(key);
        let result = scan_method_body(set, class_desc, method, stack, out);
        stack.pop();
        result
    }

    fn scan_method_body(
        set: &DexSet,
        class_desc: &str,
        method: &str,
        stack: &mut Vec<String>,
        out: &mut ScannedWrite,
    ) -> Result<(), String> {
        let Some((dex, def)) = set.find_class(class_desc) else {
            return Ok(());
        };
        let Some(cd) = dex.class_data(def).map_err(|e| e.to_string())? else {
            return Ok(());
        };
        for m in cd.direct_methods.iter().chain(cd.virtual_methods.iter()) {
            let Ok(r) = dex.method_ref(m.method_idx) else {
                continue;
            };
            if r.name != method || m.code_off == 0 {
                continue;
            }
            let code = dex.code_item(m.code_off).map_err(|e| e.to_string())?;
            scan_region(set, dex, &code.insns, 0, None, stack, out)?;
            return Ok(());
        }
        Ok(())
    }

    /// Walk the instructions of one region in execution order. Conditional
    /// branches (if/else and if-then) are collapsed to a single canonical arm:
    /// the longer `if`/`else` arm is preferred, and loops contribute their body
    /// once before the exit edge. This mirrors what the runtime actually writes
    /// and is what makes `Configuration.userSetLocale` (a `writeInt` in both
    /// arms) and `ProfilerInfo.profileFd` (a presence marker + nested write)
    /// verifiable.
    fn scan_region(
        set: &DexSet,
        dex: &DexFile,
        insns: &[u16],
        mut pc: usize,
        stop: Option<usize>,
        stack: &mut Vec<String>,
        out: &mut ScannedWrite,
    ) -> Result<Term, String> {
        let mut guard = 0usize;
        while pc < insns.len() {
            guard += 1;
            if guard > 20_000 {
                break;
            }
            if let Some(s) = stop {
                if pc == s {
                    return Ok(Term::Fall);
                }
            }
            if payload_kind(insns, pc).is_some() {
                pc += payload_len(insns, pc).unwrap_or(1);
                continue;
            }
            let Ok(insn) = decode(insns, pc) else {
                pc += 1;
                continue;
            };
            if insn.opcode.is_goto() {
                let target = (pc as i64 + i64::from(insn.target)) as usize;
                if stop.is_some() {
                    // An unconditional arm end; its target is the join point.
                    return Ok(Term::Goto(target));
                }
                if target <= pc {
                    // A backward `goto` at the top level is a loop tail.
                    return Ok(Term::Fall);
                }
                pc = target;
                continue;
            }
            if insn.opcode.is_branch() {
                let fall = pc + insn.size as usize;
                let take = (pc as i64 + i64::from(insn.target)) as usize;
                let mut fall_out = ScannedWrite::default();
                let fall_term =
                    scan_region(set, dex, insns, fall, Some(take), stack, &mut fall_out)?;
                match fall_term {
                    Term::Fall => {
                        // if-then: the fall arm is the conditional body.
                        out.calls.extend(fall_out.calls);
                        out.delegates.extend(fall_out.delegates);
                        pc = take;
                    }
                    Term::Goto(join) => {
                        if join <= pc {
                            // Loop: one body pass, then the loop exit edge.
                            out.calls.extend(fall_out.calls);
                            out.delegates.extend(fall_out.delegates);
                            pc = take;
                            continue;
                        }
                        let mut take_out = ScannedWrite::default();
                        let _ =
                            scan_region(set, dex, insns, take, Some(join), stack, &mut take_out)?;
                        if take_out.calls.len() > fall_out.calls.len() {
                            out.calls.extend(take_out.calls);
                            out.delegates.extend(take_out.delegates);
                        } else {
                            out.calls.extend(fall_out.calls);
                            out.delegates.extend(fall_out.delegates);
                        }
                        pc = join;
                    }
                }
                continue;
            }
            if insn.opcode.is_terminator() {
                return Ok(Term::Fall);
            }
            if insn.opcode.is_invoke() {
                record_invoke(set, dex, insn.index, insn.opcode.byte(), stack, out)?;
            }
            pc += insn.size as usize;
        }
        Ok(Term::Fall)
    }

    fn record_invoke(
        set: &DexSet,
        dex: &DexFile,
        index: u32,
        opcode: u8,
        stack: &mut Vec<String>,
        out: &mut ScannedWrite,
    ) -> Result<(), String> {
        let Ok(m) = dex.method_ref(index) else {
            return Ok(());
        };
        if m.class == "Landroid/os/Parcel;" && m.name.starts_with("write") {
            if m.name != "writeInterfaceToken"
                && m.name != "writeNoException"
                && m.name != "writeStackTrace"
                && m.name != "writeException"
            {
                out.calls.push(m.name.to_string());
            }
        } else if m.class == "Landroid/os/Parcel;" && m.name == "maybeWriteSquashed" {
            out.calls.push("writeInt".to_string());
        } else if m.class == "Landroid/text/TextUtils;" && m.name == "writeToParcel" {
            out.calls.push("writeString".to_string());
        } else if m.class.starts_with("Lcom/android/internal/util/Parcelling") && m.name == "parcel"
        {
            // `Parcelling.BuiltIn.ForBoolean.parcel` writes one int (null→1,
            // false→0, true→-1); `ForStringSet.parcel` writes an int count then
            // the strings (null→-1). Only the leading int is visible to a
            // linear scan.
            out.calls.push("writeInt".to_string());
        } else if m.name == "writeToParcel" && opcode == 0x6f {
            // `invoke-super`: inline the inherited field order.
            scan_method(set, m.class, "writeToParcel", stack, out)?;
        } else if m.name == "writeToParcel" || m.name == "writeCutoutToParcel" {
            // A nested Parcelable written through its own `writeToParcel`
            // (not `Parcel.writeParcelable`). Record it as a `writeParcelable`
            // op so a spec's `FieldOp::Nested` can verify the position.
            out.calls.push("writeParcelable".to_string());
            out.delegates.push(m.class.to_string());
        } else if m.name.starts_with("write")
            && m.parameters.iter().any(|p| *p == "Landroid/os/Parcel;")
        {
            // A private helper that writes into the Parcel
            // (`LinkProperties.writeAddresses`/`writeAddress`,
            // `NetworkCapabilities.writeParcelableArraySet`). Not inlining it
            // left those fields invisible to the oracle: `LinkProperties`
            // claimed 17 calls when the writer emits 30. Splice the helper's
            // own calls in, exactly like `invoke-super`.
            scan_method(set, m.class, m.name, stack, out)?;
        }
        Ok(())
    }
}
