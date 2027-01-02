//! `location` — the location service module (stub, scripted).
//!
//! The module answers the `ServiceManager` name `location`
//! (`android.location.ILocationManager`, API 34) and serves the subset of the
//! framework interface a `LocationManager` / `Geocoder` client actually uses.
//! It has **no `real` profile**: a sandbox has no GPS, no network trilateration
//! and no geocoder backend, so `scripted` (the agent drives every fix) is the
//! honest top profile.
//!
//! # The node is `core`'s, the module fills it (ADR-0029 note MODSENS)
//!
//! `LocationManager` resolves the `ILocationManager` proxy once per process
//! (`SystemServiceRegistry`) and keeps it, so the binder must not change under a
//! guest. `core` therefore **publishes** the node
//! ([`crate::core_module::FILLED_BY_MODULE`], the off/disabled answer) and this
//! module **fills** the same object on attach
//! ([`LocationService::fill`] via `ServiceHost::dynamic_object_mut`); a detach
//! empties it in place ([`LocationService::empty`]). Consequences an agent can
//! rely on: a live `raydo_services {op: "attach", id: "location"}` is visible
//! through a `LocationManager` the app created while the module was off, and a
//! live detach answers the honest disabled state on that same binder — neither
//! a stale fix nor a dead handle.
//!
//! ## Wire evidence
//!
//! * Interface: `ILocationManager.aidl` (`android-14.0.0_r75`,
//!   `location/java/android/location/ILocationManager.aidl`). AIDL numbers
//!   transactions 1..N in declaration order; [`codes`] names the ones this
//!   module serves. The mapping is confirmed by the existing core node for this
//!   descriptor, which answers `geocoderIsPresent` as code **12**
//!   (`crate::extras::LOCATION_TRANSACTION_GEOCODER_IS_PRESENT`), matching
//!   `isGeocodeAvailable`'s position in the AIDL.
//! * `Location.writeToParcel` (`core/java/android/location/Location.java:1067`):
//!   provider String8, fields mask, time i64, elapsedRealtimeNs i64,
//!   [elapsedRealtimeUncertaintyNs f64], lat f64, lng f64, [altitude f64],
//!   [speed f32], [bearing f32], [accuracy f32], [vertical accuracy f32],
//!   [speed accuracy f32], [bearing accuracy f32], [MSL altitude f64],
//!   [MSL accuracy f32], extras Bundle. Field presence is the mask written by
//!   the setters (`HAS_*_MASK` at `Location.java:98-108`).
//! * `LastLocationRequest.writeToParcel` (`LastLocationRequest.java:125`): three
//!   booleans (`hiddenFromAppOps`, `adasGnssBypass`, `locationSettingsIgnored`).
//! * `LocationRequest.writeToParcel` (`LocationRequest.java:794`): provider
//!   String16, interval i64, quality i32, expireAt i64, duration i64, maxUpdates
//!   i32, minUpdateInterval i64, minUpdateDistance f32, maxUpdateDelay i64, four
//!   booleans, WorkSource parcelable.
//! * `PendingIntent.writeToParcel` (`app/PendingIntent.java:1500`) is a single
//!   strong binder (`mTarget`, the `IIntentSender`).
//! * `ILocationListener` (`oneway`): `onLocationChanged(List<Location>,
//!   IRemoteCallback)` = 1, `onProviderEnabledChanged(String, boolean)` = 2,
//!   `onFlushComplete(int)` = 3. `ILocationCallback` (`oneway`):
//!   `onLocation(Location)` = 1. `IGeocodeCallback` (`oneway`): `onError(String)`
//!   = 1, `onResults(List<Address>)` = 2.
//! * `Geocoder` (the image): `IGeocodeListener.onResults(String,
//!   List<Address>)` is code 1, and the request carries
//!   `android.location.GeocoderParams` (`uid`, package String8, attribution
//!   String8, locale language/country/variant String8). The `android-14.0.0_r75`
//!   AIDL renamed these two calls (`reverseGeocode`/`forwardGeocode` with a
//!   request object) but the image's framework client still sends the
//!   GeocoderParams form, so that is what is served (image dex
//!   `Geocoder.getFromLocation:(DDILandroid/location/GeocodeListener;)V`).
//! * `Address.writeToParcel` (`Address.java:533`): locale language/country
//!   String16, address-line count + (index, line) pairs, feature name,
//!   admin area, sub-admin area, locality, sub-locality, thoroughfare,
//!   sub-thoroughfare, premises, postal code, country code, country name,
//!   has-latitude + latitude, has-longitude + longitude, phone, URL, extras.
//!
//! ## Framework behaviour reused (not invented)
//!
//! * **Permission**: `LocationManagerService.getLastLocation` /
//!   `registerLocationListener` / `getCurrentLocation` call
//!   `LocationPermissions.enforceLocationPermission(uid, level, PERMISSION_COARSE)`
//!   (`LocationManagerService.java:772-800, 980-998`), which throws
//!   `SecurityException` when the caller has neither `ACCESS_FINE_LOCATION` nor
//!   `ACCESS_COARSE_LOCATION`. A coarse caller gets a coarsened fix
//!   (`LocationProviderManager.getPermittedLocation` ->
//!   `LocationFudger.createCoarse`): bearing/speed/altitude/extras removed,
//!   accuracy raised to at least 200 m, coordinates snapped to a 200 m grid plus
//!   a slowly moving random offset. Until the permissions module exists the
//!   launch config stands in for the grant (`config.permissions`).
//! * `getLastLocation` returns `null` for a provider that does not exist
//!   (never an exception) and `null` when the location setting is off
//!   (`LocationProviderManager.getLastLocation` -> `isActive`).
//! * `isProviderEnabledForUser` answers `false` for an unknown provider
//!   (`LocationManagerService.LocalService.isProviderEnabledForUser`), and the
//!   gps/network/fused providers are only enabled while the location setting is
//!   on. The passive provider mirrors other providers and stays enabled
//!   (a real device answers `true` for `isProviderEnabled("passive")` with
//!   location off).
//! * `getAllProviders` lists the visible providers (`gps`, `network`, `fused`,
//!   `passive`); `getProviders(criteria, enabledOnly)` answers an empty list
//!   without a location permission (`LocationManagerService.java:697-700`).
//! * `getProviderProperties` answers the static `ProviderProperties` of the
//!   provider (`GnssLocationProvider`, `FusedLocationProvider`,
//!   `PassiveLocationProvider`; network requires network, low power, coarse
//!   accuracy) and throws `IllegalArgumentException` for an unknown provider
//!   (`LocationManagerService.java:1215`).
//! * `reverseGeocode`/`forwardGeocode` with no geocoder provider answer
//!   `callback.onError(null)` (`LocationManagerService.java:1380-1410`) and
//!   `isGeocodeAvailable` answers `false`. That is the framework's own
//!   "no geocoder" path and is what `profile: off` / an unscripted geocoder
//!   produce here.
//! * `getCurrentLocation` is a one-shot request: the callback receives exactly
//!   one `Location` (or `null`), and the returned `ICancellationSignal` cancels
//!   it (`LocationManagerService.java:772`).
//!
//! ## What is scripted, and what is not implemented
//!
//! * On attach, every provider starts with a default fix at the Googleplex
//!   (`37.4220, -122.0841`, accuracy 4.0), like the stock Android emulator.
//!   `getLastLocation`, `getCurrentLocation`, and new listener registrations
//!   receive it without `set_location`.
//!   `config.initial` replaces the default; `config.initial: "none"` or `null`
//!   starts with no fix. `reset` clears delivered fixes and the geocoder script
//!   and restores the attach-time fix.
//! * Every fix the module ever delivers is recorded (provider, lat/lng,
//!   accuracy, timestamps) and summarised in [`ModuleReport::reason`], so a
//!   verdict can cite what the session actually received.
//! * `play_track` is a **schedule**, not a thread: `Track.next_due` is published
//!   through `ServiceObject::next_delivery_deadline` and advanced point by point
//!   by `advance_timed` on the peer's idle wakeup, so updates arrive at real
//!   timing; `loop` repeats the track until `play_track` is called again,
//!   `stop_track` runs, or the module detaches (nothing to join).
//! * The PendingIntent form of `requestLocationUpdates` (transaction 5) is
//!   **delivered** (PIFILLIN): the registration keeps the caller's
//!   `IIntentSender` and every fix fires it with a **fill-in** intent, exactly
//!   like the image's `LocationProviderManager$LocationPendingIntentTransport`
//!   (`results/handoff/MODLOC3/pending-intent-dex.txt`): `new Intent()`,
//!   `putExtra("location", fix)` under
//!   `LocationManager.KEY_LOCATION_CHANGED`, plus `"providerEnabled"` for an
//!   enabled/disabled callback. The framework then merges it into the stored
//!   intent (`Intent.fillIn`, [`crate::fill_in`]) and delivers the merged
//!   broadcast/activity/service. Raydo delivers one fix per update, never a
//!   `LocationResult` batch, so the `"locations"` array form is not produced.
//! * The **listener** form (`ILocationListener`) remains the direct path: the
//!   callback is a binder the app owns, so the fix travels as the
//!   `onLocationChanged` payload instead of a fired sender.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use raydo_parcel::{BinderId, Parcel};
use serde_json::{json, Value};

use crate::error::{Result, ServiceError};
use crate::exception::{write_no_exception, EX_ILLEGAL_ARGUMENT, EX_SECURITY};
use crate::host::{CallResult, PendingDelivery, ServiceHost, ServiceObject};
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, Profile,
    SecurityClass, ServiceProvide,
};
use crate::value::Value as ParcelValue;

/// The `ServiceManager` name this module owns.
pub const SERVICE_NAME: &str = "location";
/// The AIDL descriptor of the interface it serves.
pub const DESCRIPTOR: &str = "android.location.ILocationManager";
/// Descriptor of the listener interface the module calls back into.
pub const LISTENER_DESCRIPTOR: &str = "android.location.ILocationListener";
/// Descriptor of the one-shot callback interface.
pub const CALLBACK_DESCRIPTOR: &str = "android.location.ILocationCallback";
/// Descriptor of the geocode callback the image's `Geocoder` uses.
pub const GEOCODE_CALLBACK_DESCRIPTOR: &str = "android.location.IGeocodeListener";
/// Descriptor of the cancellation signal returned by `getCurrentLocation`.
pub const CANCELLATION_DESCRIPTOR: &str = "android.os.ICancellationSignal";
/// The `PendingIntent` target descriptor the pending-intent form drives
/// (`PendingIntent.writeToParcel` carries one strong binder to an
/// `IIntentSender`). The module fires it through the session's `FireSender`
/// with the fix as the fill-in intent (PIFILLIN).
pub const INTENT_SENDER_DESCRIPTOR: &str = "android.content.IIntentSender";
/// The module id.
pub const MODULE_ID: &str = "location";

/// `ILocationManager` transaction codes this module serves (AIDL order).
pub mod codes {
    /// `Location getLastLocation(String, LastLocationRequest, String, String)`.
    pub const GET_LAST_LOCATION: u32 = 1;
    /// `ICancellationSignal getCurrentLocation(...)`.
    pub const GET_CURRENT_LOCATION: u32 = 2;
    /// `void registerLocationListener(...)`.
    pub const REGISTER_LOCATION_LISTENER: u32 = 3;
    /// `void unregisterLocationListener(ILocationListener)`.
    pub const UNREGISTER_LOCATION_LISTENER: u32 = 4;
    /// `void registerLocationPendingIntent(...)`.
    pub const REGISTER_LOCATION_PENDING_INTENT: u32 = 5;
    /// `void unregisterLocationPendingIntent(PendingIntent)`.
    pub const UNREGISTER_LOCATION_PENDING_INTENT: u32 = 6;
    /// `boolean isGeocodeAvailable()`.
    pub const IS_GEOCODE_AVAILABLE: u32 = 12;
    /// `void getFromLocation(double, double, int, GeocoderParams,
    /// IGeocodeListener)` — the image's geocoder ABI (code 13; the r75 AIDL
    /// renamed it `reverseGeocode`).
    pub const REVERSE_GEOCODE: u32 = 13;
    /// `void getFromLocationName(String, double, double, double, double, int,
    /// GeocoderParams, IGeocodeListener)` (image ABI, code 14).
    pub const FORWARD_GEOCODE: u32 = 14;
    /// `boolean hasProvider(String)`.
    pub const HAS_PROVIDER: u32 = 36;
    /// `List<String> getAllProviders()`.
    pub const GET_ALL_PROVIDERS: u32 = 37;
    /// `List<String> getProviders(Criteria, boolean)`.
    pub const GET_PROVIDERS: u32 = 38;
    /// `String getBestProvider(Criteria, boolean)`.
    pub const GET_BEST_PROVIDER: u32 = 39;
    /// `ProviderProperties getProviderProperties(String)`.
    pub const GET_PROVIDER_PROPERTIES: u32 = 40;
    /// `boolean isProviderEnabledForUser(String, int)`.
    pub const IS_PROVIDER_ENABLED_FOR_USER: u32 = 47;
    /// `boolean isLocationEnabledForUser(int)`.
    pub const IS_LOCATION_ENABLED_FOR_USER: u32 = 48;
    /// `void setLocationEnabledForUser(boolean, int)`.
    pub const SET_LOCATION_ENABLED_FOR_USER: u32 = 49;
    /// `List<GnssAntennaInfo> getGnssAntennaInfos()` — no GNSS hardware.
    pub const GET_GNSS_ANTENNA_INFOS: u32 = 18;
    /// `int getGnssYearOfHardware()`.
    pub const GET_GNSS_YEAR_OF_HARDWARE: u32 = 16;
    /// `String getGnssHardwareModelName()`.
    pub const GET_GNSS_HARDWARE_MODEL_NAME: u32 = 17;
    /// `void requestListenerFlush(String, ILocationListener, int)`.
    pub const REQUEST_LISTENER_FLUSH: u32 = 8;
    /// `void requestPendingIntentFlush(String, PendingIntent, int)`.
    pub const REQUEST_PENDING_INTENT_FLUSH: u32 = 9;
    /// `void requestGeofence(Geofence, PendingIntent, String, String)`.
    pub const REQUEST_GEOFENCE: u32 = 10;
    /// `void removeGeofence(PendingIntent)`.
    pub const REMOVE_GEOFENCE: u32 = 11;
    /// `GnssCapabilities getGnssCapabilities()`.
    pub const GET_GNSS_CAPABILITIES: u32 = 15;
    /// `void registerGnssStatusCallback(...)`.
    pub const REGISTER_GNSS_STATUS_CALLBACK: u32 = 19;
    /// `void unregisterGnssStatusCallback(...)`.
    pub const UNREGISTER_GNSS_STATUS_CALLBACK: u32 = 20;
    /// `void registerGnssNmeaCallback(...)`.
    pub const REGISTER_GNSS_NMEA_CALLBACK: u32 = 21;
    /// `void unregisterGnssNmeaCallback(...)`.
    pub const UNREGISTER_GNSS_NMEA_CALLBACK: u32 = 22;
    /// `void addGnssMeasurementsListener(...)`.
    pub const ADD_GNSS_MEASUREMENTS_LISTENER: u32 = 23;
    /// `void removeGnssMeasurementsListener(...)`.
    pub const REMOVE_GNSS_MEASUREMENTS_LISTENER: u32 = 24;
    /// `void addGnssNavigationMessageListener(...)`.
    pub const ADD_GNSS_NAVIGATION_MESSAGE_LISTENER: u32 = 26;
    /// `void removeGnssNavigationMessageListener(...)`.
    pub const REMOVE_GNSS_NAVIGATION_MESSAGE_LISTENER: u32 = 27;
    /// `void addGnssAntennaInfoListener(...)`.
    pub const ADD_GNSS_ANTENNA_INFO_LISTENER: u32 = 28;
    /// `void removeGnssAntennaInfoListener(...)`.
    pub const REMOVE_GNSS_ANTENNA_INFO_LISTENER: u32 = 29;
    /// `void addProviderRequestListener(...)`.
    pub const ADD_PROVIDER_REQUEST_LISTENER: u32 = 30;
    /// `void removeProviderRequestListener(...)`.
    pub const REMOVE_PROVIDER_REQUEST_LISTENER: u32 = 31;
    /// `int getGnssBatchSize()`.
    pub const GET_GNSS_BATCH_SIZE: u32 = 32;
    /// `void startGnssBatch(...)`.
    pub const START_GNSS_BATCH: u32 = 33;
    /// `void flushGnssBatch()`.
    pub const FLUSH_GNSS_BATCH: u32 = 34;
    /// `void stopGnssBatch()`.
    pub const STOP_GNSS_BATCH: u32 = 35;
    /// `boolean isProviderPackage(String, String, String)`.
    pub const IS_PROVIDER_PACKAGE: u32 = 41;
    /// `List<String> getProviderPackages(String)`.
    pub const GET_PROVIDER_PACKAGES: u32 = 42;
    /// `void setExtraLocationControllerPackage(String)`.
    pub const SET_EXTRA_LOCATION_CONTROLLER_PACKAGE: u32 = 43;
    /// `String getExtraLocationControllerPackage()`.
    pub const GET_EXTRA_LOCATION_CONTROLLER_PACKAGE: u32 = 44;
    /// `void setExtraLocationControllerPackageEnabled(boolean)`.
    pub const SET_EXTRA_LOCATION_CONTROLLER_PACKAGE_ENABLED: u32 = 45;
    /// `boolean isExtraLocationControllerPackageEnabled()`.
    pub const IS_EXTRA_LOCATION_CONTROLLER_PACKAGE_ENABLED: u32 = 46;
    /// `boolean isAdasGnssLocationEnabledForUser(int)`.
    pub const IS_ADAS_GNSS_LOCATION_ENABLED_FOR_USER: u32 = 50;
    /// `void setAdasGnssLocationEnabledForUser(boolean, int)`.
    pub const SET_ADAS_GNSS_LOCATION_ENABLED_FOR_USER: u32 = 51;
    /// `boolean isAutomotiveGnssSuspended()`.
    pub const IS_AUTOMOTIVE_GNSS_SUSPENDED: u32 = 52;
    /// `void setAutomotiveGnssSuspended(boolean)`.
    pub const SET_AUTOMOTIVE_GNSS_SUSPENDED: u32 = 53;
    /// `void addTestProvider(String, ProviderProperties, List<String>, String, String)`.
    pub const ADD_TEST_PROVIDER: u32 = 54;
    /// `void removeTestProvider(String, String, String)`.
    pub const REMOVE_TEST_PROVIDER: u32 = 55;
    /// `void setTestProviderLocation(String, Location, String, String)`.
    pub const SET_TEST_PROVIDER_LOCATION: u32 = 56;
    /// `void setTestProviderEnabled(String, boolean, String, String)`.
    pub const SET_TEST_PROVIDER_ENABLED: u32 = 57;
    /// `LocationTime getGnssTimeMillis()`.
    pub const GET_GNSS_TIME_MILLIS: u32 = 58;
    /// `void sendExtraCommand(String, String, inout Bundle)`.
    pub const SEND_EXTRA_COMMAND: u32 = 59;
    /// `String[] getBackgroundThrottlingWhitelist()`.
    pub const GET_BACKGROUND_THROTTLING_WHITELIST: u32 = 60;
    /// `PackageTagsList getIgnoreSettingsAllowlist()`.
    pub const GET_IGNORE_SETTINGS_ALLOWLIST: u32 = 61;
    /// `PackageTagsList getAdasAllowlist()`.
    pub const GET_ADAS_ALLOWLIST: u32 = 62;
}

/// `ILocationListener` transaction codes.
pub mod listener_codes {
    /// `onLocationChanged(List<Location>, IRemoteCallback)`.
    pub const ON_LOCATION_CHANGED: u32 = 1;
    /// `onProviderEnabledChanged(String, boolean)`.
    pub const ON_PROVIDER_ENABLED_CHANGED: u32 = 2;
    /// `onFlushComplete(int)`.
    pub const ON_FLUSH_COMPLETE: u32 = 3;
}

/// `ILocationCallback` transaction codes.
pub mod callback_codes {
    /// `onLocation(Location)`.
    pub const ON_LOCATION: u32 = 1;
}

/// `IGeocodeListener` transaction codes (the image's `Geocoder` ABI).
pub mod geocode_codes {
    /// `onResults(String error, List<Address> results)`.
    pub const ON_RESULTS: u32 = 1;
}

/// `ICancellationSignal.cancel()`.
pub const CANCELLATION_CANCEL: u32 = 1;

/// `Location.mFieldsMask` bits (`Location.java:98-108`).
pub mod mask {
    pub const ALTITUDE: i32 = 1 << 0;
    pub const SPEED: i32 = 1 << 1;
    pub const BEARING: i32 = 1 << 2;
    pub const ACCURACY: i32 = 1 << 3;
    pub const MOCK: i32 = 1 << 4;
    pub const VERTICAL_ACCURACY: i32 = 1 << 5;
    pub const SPEED_ACCURACY: i32 = 1 << 6;
    pub const BEARING_ACCURACY: i32 = 1 << 7;
    pub const ELAPSED_REALTIME_UNCERTAINTY: i32 = 1 << 8;
    pub const MSL_ALTITUDE: i32 = 1 << 9;
    pub const MSL_ALTITUDE_ACCURACY: i32 = 1 << 10;
    /// Every bit this build writes or reads.
    pub const KNOWN: i32 = ALTITUDE
        | SPEED
        | BEARING
        | ACCURACY
        | MOCK
        | VERTICAL_ACCURACY
        | SPEED_ACCURACY
        | BEARING_ACCURACY
        | ELAPSED_REALTIME_UNCERTAINTY
        | MSL_ALTITUDE
        | MSL_ALTITUDE_ACCURACY;
}

/// The four providers an API-34 phone publishes.
pub const PROVIDERS: [&str; 4] = ["gps", "network", "fused", "passive"];

const POWER_USAGE_LOW: i32 = 1;
const POWER_USAGE_HIGH: i32 = 3;
const ACCURACY_FINE: i32 = 1;
const ACCURACY_COARSE: i32 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderProperties {
    has_network_requirement: bool,
    has_satellite_requirement: bool,
    has_cell_requirement: bool,
    has_monetary_cost: bool,
    has_altitude_support: bool,
    has_speed_support: bool,
    has_bearing_support: bool,
    power_usage: i32,
    accuracy: i32,
}

fn read_criteria_enabled_only(data: &mut Parcel) -> Result<bool> {
    let criteria_present = data.read_int32()?;
    if criteria_present != 0 {
        for _ in 0..9 {
            let _ = data.read_int32()?;
        }
    }
    Ok(data.read_int32()? != 0)
}

fn provider_properties(provider: &str) -> Option<ProviderProperties> {
    let base = ProviderProperties {
        has_network_requirement: false,
        has_satellite_requirement: false,
        has_cell_requirement: false,
        has_monetary_cost: false,
        has_altitude_support: false,
        has_speed_support: false,
        has_bearing_support: false,
        power_usage: POWER_USAGE_HIGH,
        accuracy: ACCURACY_COARSE,
    };
    match provider {
        "gps" => Some(ProviderProperties {
            has_satellite_requirement: true,
            has_altitude_support: true,
            has_speed_support: true,
            has_bearing_support: true,
            accuracy: ACCURACY_FINE,
            ..base
        }),
        "network" => Some(ProviderProperties {
            has_network_requirement: true,
            power_usage: POWER_USAGE_LOW,
            ..base
        }),
        "fused" => Some(ProviderProperties {
            has_altitude_support: true,
            has_speed_support: true,
            has_bearing_support: true,
            power_usage: POWER_USAGE_LOW,
            accuracy: ACCURACY_FINE,
            ..base
        }),
        "passive" => Some(ProviderProperties {
            power_usage: POWER_USAGE_LOW,
            accuracy: ACCURACY_FINE,
            ..base
        }),
        _ => None,
    }
}

fn write_provider_properties(parcel: &mut Parcel, properties: &ProviderProperties) {
    parcel.write_int32(1);
    parcel.write_int32(i32::from(properties.has_network_requirement));
    parcel.write_int32(i32::from(properties.has_satellite_requirement));
    parcel.write_int32(i32::from(properties.has_cell_requirement));
    parcel.write_int32(i32::from(properties.has_monetary_cost));
    parcel.write_int32(i32::from(properties.has_altitude_support));
    parcel.write_int32(i32::from(properties.has_speed_support));
    parcel.write_int32(i32::from(properties.has_bearing_support));
    parcel.write_int32(properties.power_usage);
    parcel.write_int32(properties.accuracy);
}

fn read_provider_properties(parcel: &mut Parcel) -> Result<ProviderProperties> {
    Ok(ProviderProperties {
        has_network_requirement: parcel.read_int32()? != 0,
        has_satellite_requirement: parcel.read_int32()? != 0,
        has_cell_requirement: parcel.read_int32()? != 0,
        has_monetary_cost: parcel.read_int32()? != 0,
        has_altitude_support: parcel.read_int32()? != 0,
        has_speed_support: parcel.read_int32()? != 0,
        has_bearing_support: parcel.read_int32()? != 0,
        power_usage: parcel.read_int32()?,
        accuracy: parcel.read_int32()?,
    })
}

/// The stock Android emulator default fix at the Googleplex.
pub const DEFAULT_LATITUDE: f64 = 37.4220;
/// The stock Android emulator default longitude at the Googleplex.
pub const DEFAULT_LONGITUDE: f64 = -122.0841;
/// Accuracy of the built-in default fix, in metres.
pub const DEFAULT_ACCURACY: f32 = 4.0;

/// `LocationFudger.MIN_ACCURACY_M` (`fudger/LocationFudger.java:35`).
const COARSE_MIN_ACCURACY_M: f32 = 200.0;
/// `LocationFudger.APPROXIMATE_METERS_PER_DEGREE_AT_EQUATOR`.
const METERS_PER_DEGREE: f64 = 111_000.0;
/// How many delivered fixes the session keeps for a verdict to cite.
const RECORD_CAPACITY: usize = 256;

/// What a caller is allowed to receive (the framework's `PERMISSION_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PermissionLevel {
    /// Neither `ACCESS_FINE_LOCATION` nor `ACCESS_COARSE_LOCATION`.
    None,
    /// `ACCESS_COARSE_LOCATION` only: coarsened fixes, no bearing/speed/altitude.
    Coarse,
    /// `ACCESS_FINE_LOCATION`.
    Fine,
}

impl PermissionLevel {
    /// Parse the launch-config spelling (`fine`, `coarse`, `none`).
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "fine" => Some(Self::Fine),
            "coarse" => Some(Self::Coarse),
            "none" => Some(Self::None),
            _ => None,
        }
    }

    /// The wire/config spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Coarse => "coarse",
            Self::Fine => "fine",
        }
    }
}

/// One location fix the scripted feed produced.
#[derive(Clone, Debug, PartialEq)]
pub struct Fix {
    /// Provider that reported it (`gps`, `network`, ...).
    pub provider: String,
    /// Degrees, `-90..=90`.
    pub latitude: f64,
    /// Degrees, `-180..=180`.
    pub longitude: f64,
    /// Horizontal accuracy in metres (`Location.hasAccuracy()` always set).
    pub accuracy: f32,
    /// Metres above the WGS-84 ellipsoid, when scripted.
    pub altitude: Option<f64>,
    /// Metres per second, when scripted.
    pub speed: Option<f32>,
    /// Degrees, when scripted.
    pub bearing: Option<f32>,
    /// `Location.time` (wall clock, ms).
    pub time_ms: i64,
    /// `Location.elapsedRealtimeNanos`.
    pub elapsed_realtime_ns: i64,
    /// `Location.isMock()`. Off by default: a device reports GNSS fixes as real,
    /// and the verdict's `profile: scripted` row is what tells the agent.
    pub mock: bool,
}

impl Fix {
    /// A fix at `lat`,`lng` with `accuracy`, stamped now.
    #[must_use]
    pub fn now(provider: impl Into<String>, latitude: f64, longitude: f64, accuracy: f32) -> Self {
        let (time_ms, elapsed_realtime_ns) = now_stamp();
        Self {
            provider: provider.into(),
            latitude,
            longitude,
            accuracy,
            altitude: None,
            speed: None,
            bearing: None,
            time_ms,
            elapsed_realtime_ns,
            mock: false,
        }
    }

    /// The verdict/control JSON row.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut row = json!({
            "provider": self.provider,
            "lat": self.latitude,
            "lng": self.longitude,
            "accuracy": self.accuracy,
            "time": self.time_ms,
            "elapsed_realtime_ns": self.elapsed_realtime_ns,
        });
        if let Value::Object(map) = &mut row {
            if let Some(altitude) = self.altitude {
                map.insert("altitude".into(), json!(altitude));
            }
            if let Some(speed) = self.speed {
                map.insert("speed".into(), json!(speed));
            }
            if let Some(bearing) = self.bearing {
                map.insert("bearing".into(), json!(bearing));
            }
        }
        row
    }
}

/// Wall clock ms and monotonic ns, the two stamps `Location` always carries.
#[must_use]
pub fn now_stamp() -> (i64, i64) {
    let wall = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let mono = monotonic_ns() as i64;
    (wall, mono)
}

fn monotonic_ns() -> u64 {
    use rustix::time::{clock_gettime, ClockId};
    let ts = clock_gettime(ClockId::Monotonic);
    (ts.tv_sec as u64) * 1_000_000_000 + ts.tv_nsec as u64
}

/// A monotonic `elapsedRealtimeNanos` source that never repeats a value.
///
/// `LocationResult.validate` requires strictly increasing monotonic stamps
/// (`core/java/android/location/LocationResult.java:171-190`), and a scripted
/// track can deliver two points inside one clock tick, so equal stamps are
/// bumped by one nanosecond.
#[derive(Clone)]
pub struct Stamp(Arc<AtomicU64>);

impl Stamp {
    /// A fresh stamp source starting at 0.
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::new(AtomicU64::new(0)))
    }

    /// The next value (never smaller than the previous one).
    #[must_use]
    pub fn next(&self) -> i64 {
        let now = monotonic_ns();
        loop {
            let previous = self.0.load(Ordering::Acquire);
            let next = now.max(previous + 1);
            if self
                .0
                .compare_exchange(previous, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return next as i64;
            }
        }
    }
}

impl Default for Stamp {
    fn default() -> Self {
        Self::new()
    }
}

/// The destination of one registered update stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sink {
    /// `ILocationListener` (the `LocationListener` form).
    Listener(BinderId),
    /// `ILocationCallback` (the `getCurrentLocation` one-shot).
    Current(BinderId),
    /// `PendingIntent` (the `requestLocationUpdates(provider, ..., pendingIntent)`
    /// form). The value is the `IIntentSender` binder the app's
    /// `PendingIntent.writeToParcel` carried; every fix fires it with a
    /// **fill-in** intent, exactly like
    /// `LocationProviderManager$LocationPendingIntentTransport`
    /// (`results/handoff/MODLOC3/pending-intent-dex.txt`).
    PendingIntent(BinderId),
}

/// One fill-in `Intent` a PendingIntent registration must deliver, with the
/// sender it belongs to.
///
/// A fire is a **host-side AMS action** (`IIntentSender.send`), not a direct
/// app callback, so it is collected while the module's state lock is held and
/// fired after it is dropped: `Module::control` has the host that publishes the
/// fire closure, `LocationService::advance_timed` has the node's copy.
#[derive(Clone, Debug)]
pub struct PendingFire {
    /// The `IIntentSender` binder the app registered.
    pub sender: BinderId,
    /// The fill-in `Intent` the framework's transport would build.
    pub fill_in: crate::ams::IntentFacts,
}

/// One registered update stream.
#[derive(Clone, Debug)]
pub struct Registration {
    /// Where deliveries go.
    pub sink: Sink,
    /// Provider the caller asked for.
    pub provider: String,
    /// Package the caller claimed.
    pub package: String,
    /// `LocationRequest.getMinUpdateIntervalMillis()` (0 when not parsed).
    pub min_interval_ms: i64,
    /// `LocationRequest.getIntervalMillis()`.
    pub interval_ms: i64,
    /// Last fix delivered to this registration (for interval filtering).
    pub last_delivered: Option<Instant>,
}

/// A scripted geocoder answer set.
#[derive(Clone, Debug, Default)]
pub struct GeocoderScript {
    /// Whether `isGeocodeAvailable()` answers true.
    pub present: bool,
    /// Reverse-geocode answers, keyed by the scripted point (rounded to 5
    /// decimals) — nearest point within `max_distance_m` wins.
    pub places: Vec<ScriptedPlace>,
    /// Forward-geocode answers by name (case-insensitive, first match wins).
    pub by_name: BTreeMap<String, Vec<AddressRecord>>,
    /// Calls the module answered, for the session record.
    pub calls: Vec<Value>,
}

/// One place a reverse geocode can answer.
#[derive(Clone, Debug)]
pub struct ScriptedPlace {
    /// Latitude of the place.
    pub latitude: f64,
    /// Longitude of the place.
    pub longitude: f64,
    /// Answers are used within this radius (default 1000 m).
    pub max_distance_m: f64,
    /// Addresses returned for a query inside the radius.
    pub addresses: Vec<AddressRecord>,
}

/// One `Address` the scripted geocoder returns (`Address.writeToParcel` order).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AddressRecord {
    /// `Address` locale language.
    pub language: String,
    /// `Address` locale country.
    pub country: String,
    /// `Address.getAddressLine(i)` values, index order.
    pub lines: Vec<String>,
    /// `Address.getFeatureName()`.
    pub feature_name: Option<String>,
    /// `Address.getAdminArea()`.
    pub admin_area: Option<String>,
    /// `Address.getSubAdminArea()`.
    pub sub_admin_area: Option<String>,
    /// `Address.getLocality()`.
    pub locality: Option<String>,
    /// `Address.getSubLocality()`.
    pub sub_locality: Option<String>,
    /// `Address.getThoroughfare()`.
    pub thoroughfare: Option<String>,
    /// `Address.getSubThoroughfare()`.
    pub sub_thoroughfare: Option<String>,
    /// `Address.getPremises()`.
    pub premises: Option<String>,
    /// `Address.getPostalCode()`.
    pub postal_code: Option<String>,
    /// `Address.getCountryCode()`.
    pub country_code: Option<String>,
    /// `Address.getCountryName()`.
    pub country_name: Option<String>,
    /// `Address.hasLatitude()`/`getLatitude()`.
    pub latitude: Option<f64>,
    /// `Address.hasLongitude()`/`getLongitude()`.
    pub longitude: Option<f64>,
    /// `Address.getPhone()`.
    pub phone: Option<String>,
    /// `Address.getUrl()`.
    pub url: Option<String>,
}

impl AddressRecord {
    /// The control/verdict JSON row.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "language": self.language,
            "country": self.country,
            "lines": self.lines,
            "feature_name": self.feature_name,
            "locality": self.locality,
            "admin_area": self.admin_area,
            "postal_code": self.postal_code,
            "country_code": self.country_code,
            "country_name": self.country_name,
            "latitude": self.latitude,
            "longitude": self.longitude,
        })
    }
}

/// One provider's scripted state.
#[derive(Clone, Debug)]
pub struct ProviderState {
    /// Configured on/off switch (the control op and the launch config write it).
    pub enabled: bool,
    /// The last fix this provider reported.
    pub last: Option<Fix>,
    /// Monotonic counter the module uses to keep stamps increasing.
    pub last_elapsed_ns: i64,
    /// The real provider's properties when one exists (the built-ins).
    pub real_properties: Option<ProviderProperties>,
    /// The active test provider, when the provider is mocked.
    pub mock: Option<MockProviderState>,
}

/// A test provider installed by `addTestProvider`.
#[derive(Clone, Debug)]
pub struct MockProviderState {
    /// Test provider allowed state (`setTestProviderEnabled`).
    pub allowed: bool,
    /// Provider properties supplied to `addTestProvider`.
    pub properties: ProviderProperties,
    /// Package that installed the test provider.
    pub package: String,
    /// Attribution tag of the installer.
    pub attribution_tag: Option<String>,
    /// Extra attribution tags supplied with the test provider.
    pub extra_attribution_tags: Vec<String>,
}

impl ProviderState {
    fn properties(&self) -> Option<&ProviderProperties> {
        self.mock
            .as_ref()
            .map(|mock| &mock.properties)
            .or(self.real_properties.as_ref())
    }
}

/// The scripted track a `play_track` control op started.
///
/// The track is a **schedule**, not a thread: [`LocationService`] publishes
/// `next_due` through [`ServiceObject::next_delivery_deadline`] and advances it
/// from [`ServiceObject::advance_timed`], which the peer's idle turn calls. So a
/// session with no track has no pending deadline and the peer sleeps until the
/// guest speaks (zero idle wakeups), and a scheduled point lands on its deadline
/// rather than on the next poll.
#[derive(Clone, Debug)]
pub struct Track {
    /// What is playing, for the report.
    pub label: String,
    /// Points in play order.
    pub points: Vec<Fix>,
    /// Delay between points.
    pub interval: Duration,
    /// Whether to start over after the last point.
    pub repeat: bool,
    /// How many points were delivered so far.
    pub delivered: u64,
    /// When the next point is due (monotonic).
    pub next_due: Instant,
}

/// The shared, thread-safe module state.
#[derive(Default)]
pub struct LocationState {
    /// The profile the module is attached with.
    pub profile: Option<Profile>,
    /// Location setting (`Settings.Secure.LOCATION_MODE != OFF`).
    pub location_enabled: bool,
    /// What the caller may receive.
    pub permission: Option<PermissionLevel>,
    /// Provider state by name.
    pub providers: BTreeMap<String, ProviderState>,
    /// Live registrations (`ILocationListener` and one-shot callbacks).
    pub registrations: Vec<Registration>,
    /// The scripted geocoder (`None` = the framework's "no geocoder" path).
    pub geocoder: Option<GeocoderScript>,
    /// Every fix delivered in this session, oldest first (capped).
    pub delivered: VecDeque<Value>,
    /// Fixes delivered per provider.
    pub delivered_count: u64,
    /// `getCurrentLocation` requests waiting for the next fix.
    pub pending_current: Vec<(BinderId, String, Option<BinderId>)>,
    /// Cancelled `getCurrentLocation` callback binders.
    pub cancelled: BTreeSet<u64>,
    /// Provider-enabled notifications the module emitted.
    pub provider_events: Vec<Value>,
    /// The track currently playing, for the report.
    pub track: Option<Track>,
    /// `system -> app` callbacks queued for the peer to deliver.
    pub pending: Vec<PendingDelivery>,
    /// `PendingIntent` fires queued while the state lock was held (delivered
    /// after it is dropped, through the session's `IIntentSender` path).
    pub pending_fires: Vec<PendingFire>,
    /// Why a delivery was refused, for the report (`None` when clean).
    pub last_error: Option<String>,
    /// One-shot callbacks whose reference is released as soon as the delivery
    /// that uses them has been handed to the peer (`getCurrentLocation`,
    /// geocoding): they are not registrations, so they must not stay rooted.
    pub one_shot: Vec<BinderId>,
    /// The live registrations as host-held strong references (one per
    /// registered `ILocationListener`/one-shot callback, released when the
    /// registration goes away or the module detaches — `crate::refs`).
    pub refs: crate::refs::GuestRefs,
    /// The guest's wall-clock offset (`ServiceHost::guest_clock_offset_ms`):
    /// `Location.getTime()` must agree with the app's own clock.
    pub clock_offset_ms: Arc<AtomicI64>,
}

impl std::fmt::Debug for LocationState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocationState")
            .field("profile", &self.profile)
            .field("location_enabled", &self.location_enabled)
            .field("permission", &self.permission)
            .field("providers", &self.providers.keys().collect::<Vec<_>>())
            .field("registrations", &self.registrations.len())
            .field("delivered_count", &self.delivered_count)
            .field("pending", &self.pending.len())
            .finish()
    }
}

impl LocationState {
    /// A state with every provider enabled and no fix yet.
    #[must_use]
    pub fn enabled(location_enabled: bool, permission: PermissionLevel) -> Self {
        let mut providers = BTreeMap::new();
        for name in PROVIDERS {
            providers.insert(
                name.to_string(),
                ProviderState {
                    enabled: true,
                    last: None,
                    last_elapsed_ns: 0,
                    real_properties: provider_properties(name),
                    mock: None,
                },
            );
        }
        Self {
            profile: None,
            location_enabled,
            permission: Some(permission),
            providers,
            registrations: Vec::new(),
            geocoder: None,
            delivered: VecDeque::new(),
            delivered_count: 0,
            pending_current: Vec::new(),
            cancelled: BTreeSet::new(),
            provider_events: Vec::new(),
            track: None,
            pending: Vec::new(),
            pending_fires: Vec::new(),
            last_error: None,
            one_shot: Vec::new(),
            refs: crate::refs::GuestRefs::new(),
            clock_offset_ms: Arc::default(),
        }
    }

    /// The permission level, `None` when the module has not been configured.
    #[must_use]
    pub fn permission(&self) -> PermissionLevel {
        self.permission.unwrap_or(PermissionLevel::None)
    }

    /// `true` when the provider exists and is enabled for the current setting.
    ///
    /// gps/network/fused follow the location setting; passive stays enabled
    /// (a real device answers `true` for `isProviderEnabled("passive")` even
    /// with location off).
    #[must_use]
    pub fn provider_enabled(&self, name: &str) -> bool {
        let Some(state) = self.providers.get(name) else {
            return false;
        };
        if let Some(mock) = &state.mock {
            return mock.allowed && self.location_enabled;
        }
        if !state.enabled {
            return false;
        }
        name == "passive" || self.location_enabled
    }

    /// The last fix a caller with `permission` may see for `provider`.
    #[must_use]
    pub fn permitted_last(&self, provider: &str) -> Option<Fix> {
        if !self.location_enabled {
            return None;
        }
        let fix = self.providers.get(provider)?.last.clone()?;
        Some(permit(&fix, self.permission()))
    }

    /// Record one delivered fix (the verdict's citation).
    pub fn record(&mut self, fix: &Fix, sink: &str) {
        self.delivered_count += 1;
        if self.delivered.len() == RECORD_CAPACITY {
            self.delivered.pop_front();
        }
        self.delivered.push_back(json!({
            "provider": fix.provider,
            "lat": fix.latitude,
            "lng": fix.longitude,
            "accuracy": fix.accuracy,
            "time": fix.time_ms,
            "sink": sink,
        }));
    }

    /// The last delivered fix, for the report.
    #[must_use]
    pub fn last_delivered(&self) -> Option<Value> {
        self.delivered.back().cloned()
    }
}

/// Coarsen or pass through `fix` for `permission` (`LocationFudger.createCoarse`).
///
/// The random offset the framework adds is generated by `SecureRandom`; the
/// module instead snaps to the 200 m grid only and says so in the report. That
/// keeps a scripted run reproducible (the agent asserts the delivered point),
/// and it never returns a *finer* fix than the coarse permission allows.
#[must_use]
pub fn permit(fix: &Fix, permission: PermissionLevel) -> Fix {
    if permission != PermissionLevel::Coarse {
        return fix.clone();
    }
    let mut coarse = fix.clone();
    coarse.bearing = None;
    coarse.speed = None;
    coarse.altitude = None;
    let lat_granularity = COARSE_MIN_ACCURACY_M as f64 / METERS_PER_DEGREE;
    let latitude = (coarse.latitude / lat_granularity).round() * lat_granularity;
    let lon_scale = (latitude.to_radians().cos()).max(1.0 / METERS_PER_DEGREE);
    let lon_granularity = COARSE_MIN_ACCURACY_M as f64 / (METERS_PER_DEGREE * lon_scale);
    let longitude = (coarse.longitude / lon_granularity).round() * lon_granularity;
    coarse.latitude = latitude.clamp(-90.0, 90.0);
    coarse.longitude = longitude.clamp(-180.0, 180.0);
    coarse.accuracy = coarse.accuracy.max(COARSE_MIN_ACCURACY_M);
    coarse
}

/// The codec key of `android.location.Location`.
pub const LOCATION_CLASS: &str = "android.location.Location";

/// `LocationManager.KEY_LOCATION_CHANGED`: the extra the framework's
/// `LocationPendingIntentTransport` puts the fix under.
pub const KEY_LOCATION_CHANGED: &str = "location";
/// The batched companion of [`KEY_LOCATION_CHANGED`] (`"locations"`).
pub const KEY_LOCATION_CHANGED_BATCH: &str = "locations";
/// `LocationManager.KEY_PROVIDER_ENABLED`: the extra of an enabled/disabled
/// callback (`LocationPendingIntentTransport.deliverOnProviderEnabledChanged`).
pub const KEY_PROVIDER_ENABLED: &str = "providerEnabled";

/// Field indices of the [`crate::value::Parcelable`] value a `Location` payload
/// decodes to, in `Location.writeToParcel` order (image dex
/// `framework/classes2.dex`).
pub const LOCATION_PROVIDER: usize = 0;
/// `mFieldsMask`.
pub const LOCATION_FIELDS: usize = 1;
/// `mTimeMs`.
pub const LOCATION_TIME: usize = 2;
/// `mElapsedRealtimeNs`.
pub const LOCATION_ELAPSED: usize = 3;
/// `mElapsedRealtimeUncertaintyNs` (`Value::Skipped` when absent).
pub const LOCATION_ELAPSED_UNCERTAINTY: usize = 4;
/// `mLatitudeDegrees`.
pub const LOCATION_LATITUDE: usize = 5;
/// `mLongitudeDegrees`.
pub const LOCATION_LONGITUDE: usize = 6;
/// `mAltitudeMeters`.
pub const LOCATION_ALTITUDE: usize = 7;
/// `mSpeedMetersPerSecond`.
pub const LOCATION_SPEED: usize = 8;
/// `mBearingDegrees`.
pub const LOCATION_BEARING: usize = 9;
/// `mHorizontalAccuracyMeters`.
pub const LOCATION_ACCURACY: usize = 10;
/// `mAltitudeAccuracyMeters` (vertical accuracy).
pub const LOCATION_VERTICAL_ACCURACY: usize = 11;
/// `mSpeedAccuracyMetersPerSecond`.
pub const LOCATION_SPEED_ACCURACY: usize = 12;
/// `mBearingAccuracyDegrees`.
pub const LOCATION_BEARING_ACCURACY: usize = 13;
/// `mMslAltitudeMeters`.
pub const LOCATION_MSL_ALTITUDE: usize = 14;
/// `mMslAltitudeAccuracyMeters`.
pub const LOCATION_MSL_ACCURACY: usize = 15;
/// `mExtras` (`Value::Bundle(None)` for a null bundle).
pub const LOCATION_EXTRAS: usize = 16;
/// The number of fields the `Location` codec produces.
pub const LOCATION_FIELDS_COUNT: usize = 17;

/// One `Fix` as the `Location` value the codec reads and writes.
#[must_use]
pub fn location_value(fix: &Fix) -> crate::value::Parcelable {
    let mut fields = mask::ACCURACY;
    if fix.altitude.is_some() {
        fields |= mask::ALTITUDE;
    }
    if fix.speed.is_some() {
        fields |= mask::SPEED;
    }
    if fix.bearing.is_some() {
        fields |= mask::BEARING;
    }
    if fix.mock {
        fields |= mask::MOCK;
    }
    let optional = |mask_bit: i32, value: Option<ParcelValue>| -> ParcelValue {
        if fields & mask_bit != 0 {
            value.unwrap_or(ParcelValue::Skipped)
        } else {
            ParcelValue::Skipped
        }
    };
    crate::value::Parcelable::ordered(
        LOCATION_CLASS,
        vec![
            ParcelValue::Str8(Some(fix.provider.clone())),
            ParcelValue::Int(fields),
            ParcelValue::Long(fix.time_ms),
            ParcelValue::Long(fix.elapsed_realtime_ns),
            ParcelValue::Skipped,
            ParcelValue::Double(fix.latitude),
            ParcelValue::Double(fix.longitude),
            optional(mask::ALTITUDE, fix.altitude.map(ParcelValue::Double)),
            optional(mask::SPEED, fix.speed.map(ParcelValue::Float)),
            optional(mask::BEARING, fix.bearing.map(ParcelValue::Float)),
            ParcelValue::Float(fix.accuracy),
            ParcelValue::Skipped,
            ParcelValue::Skipped,
            ParcelValue::Skipped,
            ParcelValue::Skipped,
            ParcelValue::Skipped,
            ParcelValue::Bundle(None),
        ],
    )
}

/// Write one `Location` exactly as this image's `Location.writeToParcel` does.
///
/// The one writer for every path (the `ILocationListener`/`ILocationCallback`
/// payload and the `PendingIntent` fill-in extra) goes through the value layout,
/// so the two cannot disagree.
pub fn write_location(parcel: &mut Parcel, fix: &Fix) -> Result<()> {
    write_location_value(parcel, &location_value(fix))
}

/// Write a decoded `Location` value.
pub fn write_location_value(parcel: &mut Parcel, value: &crate::value::Parcelable) -> Result<()> {
    let Some(values) = value.fields() else {
        return Err(ServiceError::BadReply {
            interface: "parcelable".into(),
            method: LOCATION_CLASS.into(),
            detail: "a null Location cannot be written as a payload".into(),
        });
    };
    if values.len() != LOCATION_FIELDS_COUNT {
        return Err(ServiceError::BadReply {
            interface: "parcelable".into(),
            method: LOCATION_CLASS.into(),
            detail: format!(
                "expected {LOCATION_FIELDS_COUNT} Location fields, got {}",
                values.len()
            ),
        });
    }
    parcel.write_string8_opt(values[LOCATION_PROVIDER].as_str())?;
    let fields = values[LOCATION_FIELDS].as_int().unwrap_or(0);
    parcel.write_int32(fields);
    parcel.write_int64(values[LOCATION_TIME].as_long().unwrap_or(0));
    parcel.write_int64(values[LOCATION_ELAPSED].as_long().unwrap_or(0));
    if fields & mask::ELAPSED_REALTIME_UNCERTAINTY != 0 {
        parcel.write_double(expect_double(values, LOCATION_ELAPSED_UNCERTAINTY)?);
    }
    parcel.write_double(expect_double(values, LOCATION_LATITUDE)?);
    parcel.write_double(expect_double(values, LOCATION_LONGITUDE)?);
    if fields & mask::ALTITUDE != 0 {
        parcel.write_double(expect_double(values, LOCATION_ALTITUDE)?);
    }
    if fields & mask::SPEED != 0 {
        parcel.write_float(expect_float(values, LOCATION_SPEED)?);
    }
    if fields & mask::BEARING != 0 {
        parcel.write_float(expect_float(values, LOCATION_BEARING)?);
    }
    if fields & mask::ACCURACY != 0 {
        parcel.write_float(expect_float(values, LOCATION_ACCURACY)?);
    }
    if fields & mask::VERTICAL_ACCURACY != 0 {
        parcel.write_float(expect_float(values, LOCATION_VERTICAL_ACCURACY)?);
    }
    if fields & mask::SPEED_ACCURACY != 0 {
        parcel.write_float(expect_float(values, LOCATION_SPEED_ACCURACY)?);
    }
    if fields & mask::BEARING_ACCURACY != 0 {
        parcel.write_float(expect_float(values, LOCATION_BEARING_ACCURACY)?);
    }
    if fields & mask::MSL_ALTITUDE != 0 {
        parcel.write_double(expect_double(values, LOCATION_MSL_ALTITUDE)?);
    }
    if fields & mask::MSL_ALTITUDE_ACCURACY != 0 {
        parcel.write_float(expect_float(values, LOCATION_MSL_ACCURACY)?);
    }
    match &values[LOCATION_EXTRAS] {
        ParcelValue::Bundle(bundle) => crate::parcelable::write_bundle(parcel, bundle.as_ref())?,
        _ => {
            return Err(ServiceError::BadReply {
                interface: "parcelable".into(),
                method: LOCATION_CLASS.into(),
                detail: "Location.extras must be a Bundle".into(),
            })
        }
    }
    Ok(())
}

/// Read a `Location` payload (no class name, no presence word).
pub fn read_location_value(parcel: &mut Parcel) -> Result<crate::value::Parcelable> {
    let provider = parcel.read_string8()?;
    let fields = parcel.read_int32()?;
    if fields & !mask::KNOWN != 0 {
        // A bit this image's `writeToParcel` does not test cannot be skipped
        // safely (its payload width is unknown), so it is refused instead of
        // desynchronising every field after it.
        return Err(ServiceError::UnsupportedParcelable {
            class: format!("{LOCATION_CLASS} (field mask {fields:#x})"),
        });
    }
    let time = parcel.read_int64()?;
    let elapsed = parcel.read_int64()?;
    let elapsed_uncertainty = if fields & mask::ELAPSED_REALTIME_UNCERTAINTY != 0 {
        ParcelValue::Double(parcel.read_double()?)
    } else {
        ParcelValue::Skipped
    };
    let latitude = parcel.read_double()?;
    let longitude = parcel.read_double()?;
    let altitude = if fields & mask::ALTITUDE != 0 {
        ParcelValue::Double(parcel.read_double()?)
    } else {
        ParcelValue::Skipped
    };
    let mut optional_float = |bit: i32| -> Result<ParcelValue> {
        Ok(if fields & bit != 0 {
            ParcelValue::Float(parcel.read_float()?)
        } else {
            ParcelValue::Skipped
        })
    };
    let speed = optional_float(mask::SPEED)?;
    let bearing = optional_float(mask::BEARING)?;
    let accuracy = optional_float(mask::ACCURACY)?;
    let vertical_accuracy = optional_float(mask::VERTICAL_ACCURACY)?;
    let speed_accuracy = optional_float(mask::SPEED_ACCURACY)?;
    let bearing_accuracy = optional_float(mask::BEARING_ACCURACY)?;
    // The closure borrow ends before the MSL double is read.
    drop(optional_float);
    let msl_altitude = if fields & mask::MSL_ALTITUDE != 0 {
        ParcelValue::Double(parcel.read_double()?)
    } else {
        ParcelValue::Skipped
    };
    let msl_accuracy = if fields & mask::MSL_ALTITUDE_ACCURACY != 0 {
        ParcelValue::Float(parcel.read_float()?)
    } else {
        ParcelValue::Skipped
    };
    let extras = ParcelValue::Bundle(crate::parcelable::read_bundle(parcel)?);
    Ok(crate::value::Parcelable::ordered(
        LOCATION_CLASS,
        vec![
            ParcelValue::Str8(provider),
            ParcelValue::Int(fields),
            ParcelValue::Long(time),
            ParcelValue::Long(elapsed),
            elapsed_uncertainty,
            ParcelValue::Double(latitude),
            ParcelValue::Double(longitude),
            altitude,
            speed,
            bearing,
            accuracy,
            vertical_accuracy,
            speed_accuracy,
            bearing_accuracy,
            msl_altitude,
            msl_accuracy,
            extras,
        ],
    ))
}

fn expect_double(values: &[ParcelValue], index: usize) -> Result<f64> {
    match values.get(index) {
        Some(ParcelValue::Double(value)) => Ok(*value),
        other => Err(ServiceError::BadReply {
            interface: "parcelable".into(),
            method: LOCATION_CLASS.into(),
            detail: format!("Location field {index} is not a double: {other:?}"),
        }),
    }
}

fn expect_float(values: &[ParcelValue], index: usize) -> Result<f32> {
    match values.get(index) {
        Some(ParcelValue::Float(value)) => Ok(*value),
        other => Err(ServiceError::BadReply {
            interface: "parcelable".into(),
            method: LOCATION_CLASS.into(),
            detail: format!("Location field {index} is not a float: {other:?}"),
        }),
    }
}

fn mock_fix_from_location(value: &crate::value::Parcelable) -> Result<Option<Fix>> {
    let Some(values) = value.fields() else {
        return Ok(None);
    };
    let fields = values
        .get(LOCATION_FIELDS)
        .and_then(ParcelValue::as_int)
        .unwrap_or(0);
    let provider = values
        .get(LOCATION_PROVIDER)
        .and_then(ParcelValue::as_str)
        .map(str::to_string);
    let time_ms = values
        .get(LOCATION_TIME)
        .and_then(ParcelValue::as_long)
        .unwrap_or(0);
    let elapsed_realtime_ns = values
        .get(LOCATION_ELAPSED)
        .and_then(ParcelValue::as_long)
        .unwrap_or(0);
    if provider.is_none() || fields & mask::ACCURACY == 0 || time_ms == 0 || elapsed_realtime_ns == 0
    {
        return Ok(None);
    }
    Ok(Some(Fix {
        provider: provider.unwrap_or_default(),
        latitude: expect_double(values, LOCATION_LATITUDE)?,
        longitude: expect_double(values, LOCATION_LONGITUDE)?,
        accuracy: expect_float(values, LOCATION_ACCURACY)?,
        altitude: if fields & mask::ALTITUDE != 0 {
            Some(expect_double(values, LOCATION_ALTITUDE)?)
        } else {
            None
        },
        speed: if fields & mask::SPEED != 0 {
            Some(expect_float(values, LOCATION_SPEED)?)
        } else {
            None
        },
        bearing: if fields & mask::BEARING != 0 {
            Some(expect_float(values, LOCATION_BEARING)?)
        } else {
            None
        },
        time_ms,
        elapsed_realtime_ns,
        mock: true,
    }))
}

/// The fill-in `Intent` a `PendingIntent` fix delivery carries.
///
/// `LocationProviderManager$LocationPendingIntentTransport.deliverOnLocationChanged`
/// builds `new Intent()` and `putExtra("location", result.getLastLocation())`
/// (`results/handoff/MODLOC3/pending-intent-dex.txt`), then hands it to
/// `PendingIntent.send(context, code, intent)` — the fill-in.
///
/// Raydo delivers one fix per registration per update, never a
/// `LocationResult` batch, so the `"locations"` array form is not produced:
/// the module has no batched result to hand over. The key is still declared
/// ([`KEY_LOCATION_CHANGED_BATCH`]) so the gap is named, not implied.
#[must_use]
pub fn fix_fill_in(fix: &Fix) -> crate::ams::IntentFacts {
    let mut intent = crate::ams::IntentFacts::default();
    intent.extras.insert(
        KEY_LOCATION_CHANGED.to_string(),
        crate::ams::Extra::Parcelable(location_value(fix)),
    );
    intent
}

/// The fill-in `Intent` of an enabled/disabled callback
/// (`deliverOnProviderEnabledChanged`: `putExtra("providerEnabled", enabled)`).
#[must_use]
pub fn provider_enabled_fill_in(enabled: bool) -> crate::ams::IntentFacts {
    let mut intent = crate::ams::IntentFacts::default();
    intent.extras.insert(
        KEY_PROVIDER_ENABLED.to_string(),
        crate::ams::Extra::Bool(enabled),
    );
    intent
}

/// Write a `Location` as a nullable typed object (`readTypedObject`).
pub fn write_location_opt(parcel: &mut Parcel, fix: Option<&Fix>) -> Result<()> {
    match fix {
        None => parcel.write_int32(0),
        Some(fix) => {
            parcel.write_int32(1);
            write_location(parcel, fix)?;
        }
    }
    Ok(())
}

/// Write an `Address` exactly as `Address.writeToParcel` does.
pub fn write_address(parcel: &mut Parcel, address: &AddressRecord) -> Result<()> {
    parcel.write_string16(&address.language)?;
    parcel.write_string16(&address.country)?;
    parcel.write_int32(i32::try_from(address.lines.len()).unwrap_or(0));
    for (index, line) in address.lines.iter().enumerate() {
        parcel.write_int32(i32::try_from(index).unwrap_or(0));
        parcel.write_string16(line)?;
    }
    for field in [
        &address.feature_name,
        &address.admin_area,
        &address.sub_admin_area,
        &address.locality,
        &address.sub_locality,
        &address.thoroughfare,
        &address.sub_thoroughfare,
        &address.premises,
        &address.postal_code,
        &address.country_code,
        &address.country_name,
    ] {
        parcel.write_string16_opt(field.as_deref())?;
    }
    match address.latitude {
        Some(latitude) => {
            parcel.write_int32(1);
            parcel.write_double(latitude);
        }
        None => parcel.write_int32(0),
    }
    match address.longitude {
        Some(longitude) => {
            parcel.write_int32(1);
            parcel.write_double(longitude);
        }
        None => parcel.write_int32(0),
    }
    parcel.write_string16_opt(address.phone.as_deref())?;
    parcel.write_string16_opt(address.url.as_deref())?;
    // extras: a null Bundle.
    parcel.write_int32(-1);
    Ok(())
}

/// Write `List<Address>` as `writeTypedList` does.
pub fn write_addresses(parcel: &mut Parcel, addresses: &[AddressRecord]) -> Result<()> {
    parcel.write_int32(i32::try_from(addresses.len()).unwrap_or(0));
    for address in addresses {
        // `writeTypedObject` writes the presence word first.
        parcel.write_int32(1);
        write_address(parcel, address)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Control operations
// ---------------------------------------------------------------------------

const CONTROL_OPS: [ControlOp; 9] = [
    ControlOp {
        name: "set_location",
        args: "{lat, lng, provider?, accuracy?, altitude?, speed?, bearing?, mock?} — one fix",
    },
    ControlOp {
        name: "play_track",
        args: "{points: [{lat, lng, ...}], interval_ms, loop?, provider?} — updates at real timing",
    },
    ControlOp {
        name: "stop_track",
        args: "none — stops a running play_track",
    },
    ControlOp {
        name: "set_provider_enabled",
        args: "{provider, enabled} — toggles a provider and notifies its listeners",
    },
    ControlOp {
        name: "set_location_enabled",
        args: "{enabled} — the Settings.Secure location setting",
    },
    ControlOp {
        name: "set_permission",
        args: "{level: fine|coarse|none} — what callers may receive",
    },
    ControlOp {
        name: "set_geocoder",
        args: "{present?, places?, by_name?} — scripted geocoder answers (`present:false` = none)",
    },
    ControlOp {
        name: "delivered",
        args: "none — every fix delivered in this session (a verdict cites this)",
    },
    ControlOp {
        name: "reset",
        args: "none — clears delivered fixes and geocoder, restores the attach-time fix",
    },
];

/// The manifest. Static, so `Module::manifest` can hand out `&'static`.
fn manifest_ref() -> &'static ModuleManifest {
    static MANIFEST: ModuleManifest = ModuleManifest {
        id: MODULE_ID,
        version: "1.0.0",
        summary: "location: scripted providers, default Googleplex fix, tracks and geocoder (no GPS in a sandbox)",
        services: &[ServiceProvide {
            name: SERVICE_NAME,
            descriptor: DESCRIPTOR,
        }],
        providers: &[],
        broadcasts: &[],
        windows: &[],
        system_apps: &[],
        requires: &[],
        requires_host_tools: &[],
        profiles: &[Profile::Stub, Profile::Scripted],
        budget: Budget {
            ram_mib: 2,
            startup_ms: 10,
        },
        attach: AttachMode::Hot,
        controls: &CONTROL_OPS,
        security: SecurityClass::InProcess,
        process_initializers: &[],
        features: &[],
        // ADR-0029 note (MODSENS): `location`'s framework client caches the
        // `ILocationManager` proxy, so `core` publishes the node
        // (`core_module::FILLED_BY_MODULE`) and this module fills it. The name is
        // not taken over: an attach must not replace the binder, and a detach
        // empties the node back to the honest disabled answer.
        replaces: &[],
    };
    &MANIFEST
}

/// The module: the shared state the service node and a `play_track` schedule
/// read (`location` needs no thread: the peer's deadline wakeup drives it).
pub struct LocationModule {
    state: Arc<Mutex<LocationState>>,
    /// Monotonic stamp source shared with the service node.
    last_stamp: Stamp,
    /// The session's `IIntentSender` delivery path (a `control` op's fixes fire
    /// a `PendingIntent` registration through it after the state lock is
    /// dropped).
    fire: Option<crate::host::FireSender>,
    profile: Profile,
    initial_fix: InitialFix,
}

#[derive(Clone, Debug)]
enum InitialFix {
    Default,
    None,
    Custom(Fix),
}

impl LocationModule {
    /// A detached module.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(LocationState::default())),
            last_stamp: Stamp::new(),
            fire: None,
            profile: Profile::Off,
            initial_fix: InitialFix::Default,
        }
    }

    /// Fire every `PendingIntent` delivery queued since the last call, outside
    /// the state lock. Returns how many fired; a failure is a structured error
    /// so a `service_ctl` reply never claims a delivery that did not happen.
    fn fire_pending(&mut self) -> Result<usize> {
        let fires = {
            let mut state = self.lock();
            std::mem::take(&mut state.pending_fires)
        };
        if fires.is_empty() {
            return Ok(0);
        }
        let Some(fire) = self.fire.clone() else {
            let error = format!(
                "{} PendingIntent delivery(ies) could not be fired: this host publishes no \
                 IIntentSender path",
                fires.len()
            );
            self.lock().last_error = Some(error.clone());
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: error,
            });
        };
        let mut fired = 0;
        for pending in fires {
            match fire(pending.sender.0, 0, Some(pending.fill_in)) {
                Ok(evidence) => {
                    fired += 1;
                    if let Err(error) = &evidence.outcome {
                        self.lock().last_error = Some(format!(
                            "PendingIntent {:#x} fired but the delivery failed: {error}",
                            pending.sender.0
                        ));
                    }
                }
                Err(error) => {
                    let detail = format!(
                        "PendingIntent {:#x} could not be fired: {error}",
                        pending.sender.0
                    );
                    self.lock().last_error = Some(detail.clone());
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail,
                    });
                }
            }
        }
        Ok(fired)
    }

    /// The manifest (tests and the registry).
    #[must_use]
    pub fn manifest_ref() -> &'static ModuleManifest {
        manifest_ref()
    }

    fn lock(&self) -> MutexGuard<'_, LocationState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Stop the schedule (detach and `stop_track`): the node's
    /// `next_delivery_deadline` answers `None` from then on.
    fn stop_track(&mut self) {
        self.lock().track = None;
    }

    /// The `delivered` control answer.
    fn delivered_json(&self) -> Value {
        let state = self.lock();
        json!({
            "count": state.delivered_count,
            "fixes": state.delivered.iter().cloned().collect::<Vec<_>>(),
            "registrations": state.registrations.len(),
            "track": state.track.as_ref().map(|track| json!({
                "label": track.label,
                "points": track.points.len(),
                "interval_ms": track.interval.as_millis(),
                "loop": track.repeat,
                "delivered": track.delivered,
            })),
        })
    }
}

impl Default for LocationModule {
    fn default() -> Self {
        Self::new()
    }
}

/// Push `fix` to the registrations that match it and resolve pending
/// `getCurrentLocation` callbacks. Returns the number of deliveries queued.
fn deliver_to_registrations(state: &mut LocationState, stamp: &Stamp, mut fix: Fix) -> usize {
    if !state.location_enabled {
        return 0;
    }
    fix.elapsed_realtime_ns = stamp.next();
    if let Some(provider) = state.providers.get_mut(fix.provider.as_str()) {
        provider.last = Some(fix.clone());
        provider.last_elapsed_ns = fix.elapsed_realtime_ns;
    } else {
        state.last_error = Some(format!(
            "provider {:?} does not exist; fix not stored",
            fix.provider
        ));
        return 0;
    }
    let route_provider = fix.provider.clone();
    deliver_to_sinks(state, &route_provider, &fix)
}

fn deliver_to_sinks(state: &mut LocationState, route_provider: &str, fix: &Fix) -> usize {
    if !state.provider_enabled(route_provider) {
        return 0;
    }
    let permission = state.permission();
    let mut delivered = 0;
    let mut i = 0;
    while i < state.registrations.len() {
        let (provider, sink) = {
            let registration = &state.registrations[i];
            (registration.provider.clone(), registration.sink)
        };
        // gps/network receive their own fixes; fused and passive mirror every
        // provider (the scripted fused stream is the union of all fixes).
        let interested =
            provider == route_provider || provider == "fused" || provider == "passive";
        if !interested {
            i += 1;
            continue;
        }
        let permitted = permit(fix, permission);
        // A `PendingIntent` registration fires the app's `IIntentSender` with the
        // fix as the fill-in `Intent`, exactly like the framework's
        // `LocationPendingIntentTransport`. The fire is a host-side AMS action
        // (it must not run under this lock), so it is queued and fired by the
        // caller after the lock is dropped.
        let sink_name = match sink {
            Sink::Listener(binder) => {
                state.pending.push(location_delivery(binder, &permitted));
                "listener"
            }
            Sink::Current(binder) => {
                state.pending.push(current_delivery(binder, &permitted));
                "current"
            }
            Sink::PendingIntent(sender) => {
                state.pending_fires.push(PendingFire {
                    sender,
                    fill_in: fix_fill_in(&permitted),
                });
                "pending_intent"
            }
        };
        state.delivered_count += 1;
        if state.delivered.len() == RECORD_CAPACITY {
            state.delivered.pop_front();
        }
        state.delivered.push_back(json!({
            "provider": permitted.provider,
            "lat": permitted.latitude,
            "lng": permitted.longitude,
            "accuracy": permitted.accuracy,
            "time": permitted.time_ms,
            "sink": sink_name,
        }));
        delivered += 1;
        if matches!(sink, Sink::Current(_)) {
            state.registrations.remove(i);
        } else {
            i += 1;
        }
    }
    // One-shot callbacks that were waiting for any fix.
    let mut still_waiting = Vec::new();
    for (callback, provider, _) in std::mem::take(&mut state.pending_current) {
        if provider == route_provider || provider == "fused" || provider == "passive" {
            let permitted = permit(fix, permission);
            state.pending.push(current_delivery(callback, &permitted));
            state.delivered_count += 1;
            if state.delivered.len() == RECORD_CAPACITY {
                state.delivered.pop_front();
            }
            state.delivered.push_back(json!({
                "provider": permitted.provider,
                "lat": permitted.latitude,
                "lng": permitted.longitude,
                "accuracy": permitted.accuracy,
                "time": permitted.time_ms,
                "sink": "current",
            }));
            delivered += 1;
        } else {
            still_waiting.push((callback, provider, None));
        }
    }
    state.pending_current = still_waiting;
    delivered
}

fn notify_mock_provider_enabled(state: &mut LocationState, provider: &str, enabled: bool) {
    let sinks: Vec<BinderId> = state
        .registrations
        .iter()
        .filter(|registration| registration.provider == provider)
        .filter_map(|registration| match registration.sink {
            Sink::Listener(binder) => Some(binder),
            Sink::Current(_) | Sink::PendingIntent(_) => None,
        })
        .collect();
    for sink in &sinks {
        state
            .pending
            .push(provider_delivery(*sink, provider, enabled));
    }
    let senders: Vec<BinderId> = state
        .registrations
        .iter()
        .filter(|registration| registration.provider == provider)
        .filter_map(|registration| match registration.sink {
            Sink::PendingIntent(sender) => Some(sender),
            Sink::Listener(_) | Sink::Current(_) => None,
        })
        .collect();
    for sender in &senders {
        state.pending_fires.push(PendingFire {
            sender: *sender,
            fill_in: provider_enabled_fill_in(enabled),
        });
    }
    state.provider_events.push(json!({
        "provider": provider,
        "enabled": enabled,
        "reason": "mock_location",
        "listeners": sinks.len(),
        "pending_intents": senders.len(),
    }));
}

fn apply_provider_transition(state: &mut LocationState, provider: &str, old_enabled: bool) {
    let enabled = state.provider_enabled(provider);
    if enabled == old_enabled {
        return;
    }
    if !enabled {
        if let Some(provider_state) = state.providers.get_mut(provider) {
            provider_state.last = None;
        }
    }
    notify_mock_provider_enabled(state, provider, enabled);
}

/// `ILocationListener.onLocationChanged(List<Location>, IRemoteCallback)`.
fn location_delivery(target: BinderId, fix: &Fix) -> PendingDelivery {
    let mut data = Parcel::new();
    // oneway: no exception header on the wire for the request.
    let _ = data.write_interface_token(LISTENER_DESCRIPTOR);
    let _ = data.write_int32(1); // writeTypedList size
    let _ = data.write_int32(1); // element present
    let _ = write_location(&mut data, fix);
    let _ = data.write_strong_binder_opt(None); // IRemoteCallback
    PendingDelivery {
        target,
        interface: LISTENER_DESCRIPTOR.to_string(),
        code: listener_codes::ON_LOCATION_CHANGED,
        method: "onLocationChanged".into(),
        data,
    }
}

/// `ILocationCallback.onLocation(Location)`.
fn current_delivery(target: BinderId, fix: &Fix) -> PendingDelivery {
    let mut data = Parcel::new();
    let _ = data.write_interface_token(CALLBACK_DESCRIPTOR);
    let _ = write_location_opt(&mut data, Some(fix));
    PendingDelivery {
        target,
        interface: CALLBACK_DESCRIPTOR.to_string(),
        code: callback_codes::ON_LOCATION,
        method: "onLocation".into(),
        data,
    }
}

/// `ILocationCallback.onLocation(null)` — the disabled-provider answer.
fn current_null_delivery(target: BinderId) -> PendingDelivery {
    let mut data = Parcel::new();
    let _ = data.write_interface_token(CALLBACK_DESCRIPTOR);
    let _ = write_location_opt(&mut data, None);
    PendingDelivery {
        target,
        interface: CALLBACK_DESCRIPTOR.to_string(),
        code: callback_codes::ON_LOCATION,
        method: "onLocation".into(),
        data,
    }
}

/// `ILocationListener.onFlushComplete(int)`.
fn flush_delivery(target: BinderId, request_code: i32) -> PendingDelivery {
    let mut data = Parcel::new();
    let _ = data.write_interface_token(LISTENER_DESCRIPTOR);
    let _ = data.write_int32(request_code);
    PendingDelivery {
        target,
        interface: LISTENER_DESCRIPTOR.to_string(),
        code: listener_codes::ON_FLUSH_COMPLETE,
        method: "onFlushComplete".into(),
        data,
    }
}

/// `ILocationListener.onProviderEnabledChanged(String, boolean)`.
fn provider_delivery(target: BinderId, provider: &str, enabled: bool) -> PendingDelivery {
    let mut data = Parcel::new();
    let _ = data.write_interface_token(LISTENER_DESCRIPTOR);
    let _ = data.write_string16(provider);
    let _ = data.write_int32(i32::from(enabled));
    PendingDelivery {
        target,
        interface: LISTENER_DESCRIPTOR.to_string(),
        code: listener_codes::ON_PROVIDER_ENABLED_CHANGED,
        method: "onProviderEnabledChanged".into(),
        data,
    }
}

/// `IGeocodeListener.onResults(String error, List<Address> results)`.
///
/// One oneway transaction carries either the addresses or the error string
/// (the image's `IGeocodeListener`, code 1; `Geocoder.GeocodeImpl` turns a
/// non-null error into `GeocodeListener.onError`).
fn geocode_delivery(
    target: BinderId,
    result: std::result::Result<&[AddressRecord], Option<&str>>,
) -> PendingDelivery {
    let mut data = Parcel::new();
    let _ = data.write_interface_token(GEOCODE_CALLBACK_DESCRIPTOR);
    match result {
        Ok(addresses) => {
            // Oneway callbacks carry only their arguments: the transaction code
            // is the code, never a parcel word.
            let _ = data.write_string16_opt(None);
            let _ = write_addresses(&mut data, addresses);
        }
        Err(message) => {
            let _ = data.write_string16_opt(message);
            // A null typed list is `-1` (`Parcel.writeTypedList(null)`).
            let _ = data.write_int32(-1);
        }
    }
    PendingDelivery {
        target,
        interface: GEOCODE_CALLBACK_DESCRIPTOR.to_string(),
        code: geocode_codes::ON_RESULTS,
        method: "onResults".into(),
        data,
    }
}

/// `GeocoderParams`: the parcelable the image's geocoder call carries.
#[derive(Clone, Debug, Default)]
struct GeocoderParams {
    language: String,
    country: String,
    variant: String,
    package: String,
}

/// Read `android.location.GeocoderParams` (presence word, uid, package,
/// attribution tag, locale language/country/variant — all String8).
fn read_geocoder_params(data: &mut Parcel) -> Result<GeocoderParams> {
    let present = data.read_int32()?;
    if present == 0 {
        return Ok(GeocoderParams::default());
    }
    let _uid = data.read_int32()?;
    let package = data.read_string8()?.unwrap_or_default();
    let _attribution_tag = data.read_string8()?;
    let language = data.read_string8()?.unwrap_or_default();
    let country = data.read_string8()?.unwrap_or_default();
    let variant = data.read_string8()?.unwrap_or_default();
    Ok(GeocoderParams {
        language,
        country,
        variant,
        package,
    })
}

/// The `ILocationManager` node.
///
/// ADR-0029 note (MODSENS): this object is **core's** — `core` publishes the
/// node (`core_module::FILLED_BY_MODULE`) in its off state and the `location`
/// module fills it while attached. `LocationManager` resolves the
/// `ILocationManager` proxy once per process and keeps it
/// (`SystemServiceRegistry`), so a hot attach must reuse the same binder and a
/// detach must empty it in place rather than free it.
pub struct LocationService {
    state: Arc<Mutex<LocationState>>,
    /// The session's monotonic stamp source (a delivered fix carries it).
    stamp: Stamp,
    /// The session's `IIntentSender` delivery path: a `PendingIntent`
    /// registration fires through it (a host-side AMS action, never a direct
    /// app callback).
    fire: Option<crate::host::FireSender>,
    /// True once the module filled this node; `false` is the disabled-device
    /// answer a phone publishes with location off (and what a detach restores).
    filled: bool,
    appops: Option<Arc<Mutex<crate::declared::AppOpsState>>>,
    permissions: Option<Arc<Mutex<crate::permissions::PermissionStore>>>,
}

impl LocationService {
    /// The node in its **off** state: what `core` publishes for a device with
    /// location off. It answers `isGeocodeAvailable`, `isProviderEnabledForUser`
    /// and `isLocationEnabledForUser` false, returns the structured "not
    /// attached" error for provider data calls, and serves no fix.
    #[must_use]
    pub fn off() -> Self {
        Self {
            state: Arc::new(Mutex::new(LocationState::default())),
            stamp: Stamp::new(),
            fire: None,
            filled: false,
            appops: None,
            permissions: None,
        }
    }

    /// Install the scripted state into the node `core` published.
    ///
    /// Called by [`LocationModule::attach`]: no second registration is made, so
    /// a guest that already holds the `ILocationManager` proxy keeps talking to
    /// the same binder and starts receiving fixes.
    pub fn fill(
        &mut self,
        state: Arc<Mutex<LocationState>>,
        stamp: Stamp,
        fire: Option<crate::host::FireSender>,
        appops: Arc<Mutex<crate::declared::AppOpsState>>,
        permissions: Arc<Mutex<crate::permissions::PermissionStore>>,
    ) {
        self.state = state;
        self.stamp = stamp;
        self.fire = fire;
        self.appops = Some(appops);
        self.permissions = Some(permissions);
        self.filled = true;
    }

    /// Empty the node back to the honest disabled answer (a detach, or a
    /// `core` re-install): every registration and fix is dropped, and the same
    /// binder answers the off node from now on.
    pub fn empty(&mut self) {
        self.state = Arc::new(Mutex::new(LocationState::default()));
        self.stamp = Stamp::new();
        self.fire = None;
        self.filled = false;
        self.appops = None;
        self.permissions = None;
    }

    fn check_mock_location(&self, package: &str) -> Result<bool> {
        const OP_MOCK_LOCATION: i32 = 58;
        let uid = raydo_parcel::calling_uid();
        let uid_i = i32::try_from(uid).unwrap_or(i32::MAX);
        let store_guard = self
            .permissions
            .as_ref()
            .map(|store| store.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        let store = store_guard.as_deref();
        let mode = match &self.appops {
            Some(appops) => {
                let mut state = appops
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let mode = state.op_mode(OP_MOCK_LOCATION, uid_i, package, store);
                state.notes.push((OP_MOCK_LOCATION, uid_i, package.to_string()));
                mode
            }
            None => crate::declared::appops_default_mode(OP_MOCK_LOCATION)
                .unwrap_or(crate::declared::MODE_ERRORED),
        };
        match mode {
            crate::declared::MODE_ALLOWED => Ok(true),
            crate::declared::MODE_ERRORED => Err(ServiceError::android(
                EX_SECURITY,
                format!("{package} from uid {uid} not allowed to perform MOCK_LOCATION"),
            )),
            _ => Ok(false),
        }
    }

    /// Fire every `PendingIntent` delivery queued since the last call.
    ///
    /// Runs **outside** the state lock: a fire replays the app's sender through
    /// the AMS (a broadcast/activity/service start), which must not happen while
    /// the location state is held. A failed fire is recorded as the module's
    /// `last_error`, never counted as delivered.
    fn fire_pending(&mut self) {
        let fires = {
            let mut state = self.lock();
            std::mem::take(&mut state.pending_fires)
        };
        if fires.is_empty() {
            return;
        }
        let Some(fire) = self.fire.clone() else {
            self.lock().last_error = Some(format!(
                "{} PendingIntent delivery(ies) could not be fired: this host publishes no \
                 IIntentSender path",
                fires.len()
            ));
            return;
        };
        for pending in fires {
            match fire(pending.sender.0, 0, Some(pending.fill_in)) {
                Ok(evidence) => {
                    let mut state = self.lock();
                    match &evidence.outcome {
                        Ok(_) => {}
                        Err(error) => {
                            state.last_error = Some(format!(
                                "PendingIntent {:#x} fired but the delivery failed: {error}",
                                pending.sender.0
                            ));
                        }
                    }
                }
                Err(error) => {
                    self.lock().last_error = Some(format!(
                        "PendingIntent {:#x} could not be fired: {error}",
                        pending.sender.0
                    ));
                }
            }
        }
    }

    /// True while the module has filled this node.
    #[must_use]
    pub fn is_filled(&self) -> bool {
        self.filled
    }

    /// The off node's answer: the framework's disabled-device truth. A phone
    /// with location off still answers the enabled-status queries false, the
    /// static provider metadata (`getProviderProperties`, `hasProvider`,
    /// `getAllProviders`), the empty provider selection queries, null last and
    /// current locations, accepted listener/GNSS/geofence registrations and
    /// no-op extra commands. Only system/test-provider calls stay
    /// `UNSUPPORTED_ANDROID_API`.
    fn off_transact(&mut self, code: u32, data: &mut Parcel, reply: &mut Parcel) -> Result<bool> {
        match code {
            codes::GET_LAST_LOCATION => {
                let _ = self.read_last_location_args(data)?;
                write_no_exception(reply);
                write_location_opt(reply, None)?;
                Ok(true)
            }
            codes::GET_CURRENT_LOCATION => {
                let _provider = data.read_string16()?;
                let _ = Self::read_location_request(data)?;
                let Some(callback) = data.read_strong_binder()? else {
                    return Err(
                        self.illegal_argument("getCurrentLocation: null ILocationCallback".into())
                    );
                };
                let _package = data.read_string16()?;
                let _attribution = data.read_string16()?;
                let _listener_id = data.read_string16()?;
                {
                    let mut state = self.lock();
                    state.refs.hold(callback);
                    state.one_shot.push(callback);
                    state.pending.push(current_null_delivery(callback));
                }
                write_no_exception(reply);
                reply.write_int32(0);
                Ok(true)
            }
            codes::REGISTER_LOCATION_LISTENER => {
                let provider = data.read_string16()?.unwrap_or_default();
                let _ = Self::read_location_request(data)?;
                let listener = data.read_strong_binder()?;
                let _package = data.read_string16()?;
                let _attribution = data.read_string16()?;
                let _listener_id = data.read_string16()?;
                if let Some(listener) = listener {
                    let mut state = self.lock();
                    state.refs.hold(listener);
                    state.one_shot.push(listener);
                    state
                        .pending
                        .push(provider_delivery(listener, &provider, false));
                }
                write_no_exception(reply);
                Ok(true)
            }
            codes::UNREGISTER_LOCATION_LISTENER
            | codes::REGISTER_LOCATION_PENDING_INTENT
            | codes::UNREGISTER_LOCATION_PENDING_INTENT
            | codes::REQUEST_PENDING_INTENT_FLUSH
            | codes::REQUEST_GEOFENCE
            | codes::REMOVE_GEOFENCE
            | codes::REGISTER_GNSS_STATUS_CALLBACK
            | codes::UNREGISTER_GNSS_STATUS_CALLBACK
            | codes::REGISTER_GNSS_NMEA_CALLBACK
            | codes::UNREGISTER_GNSS_NMEA_CALLBACK
            | codes::ADD_GNSS_MEASUREMENTS_LISTENER
            | codes::REMOVE_GNSS_MEASUREMENTS_LISTENER
            | codes::ADD_GNSS_NAVIGATION_MESSAGE_LISTENER
            | codes::REMOVE_GNSS_NAVIGATION_MESSAGE_LISTENER
            | codes::ADD_GNSS_ANTENNA_INFO_LISTENER
            | codes::REMOVE_GNSS_ANTENNA_INFO_LISTENER
            | codes::ADD_PROVIDER_REQUEST_LISTENER
            | codes::REMOVE_PROVIDER_REQUEST_LISTENER
            | codes::START_GNSS_BATCH
            | codes::FLUSH_GNSS_BATCH
            | codes::STOP_GNSS_BATCH
            | codes::SET_EXTRA_LOCATION_CONTROLLER_PACKAGE
            | codes::SET_EXTRA_LOCATION_CONTROLLER_PACKAGE_ENABLED
            | codes::SET_ADAS_GNSS_LOCATION_ENABLED_FOR_USER
            | codes::SET_AUTOMOTIVE_GNSS_SUSPENDED => {
                write_no_exception(reply);
                Ok(true)
            }
            codes::REQUEST_LISTENER_FLUSH => {
                let _provider = data.read_string16()?;
                let listener = data.read_strong_binder()?;
                let request_code = data.read_int32()?;
                if let Some(listener) = listener {
                    let mut state = self.lock();
                    state.refs.hold(listener);
                    state.one_shot.push(listener);
                    state.pending.push(flush_delivery(listener, request_code));
                }
                write_no_exception(reply);
                Ok(true)
            }
            codes::IS_GEOCODE_AVAILABLE => {
                // `Geocoder.isPresent()` asks this ahead of every geocode call; a
                // device with no geocoder provider answers false.
                write_no_exception(reply);
                reply.write_int32(0);
                Ok(true)
            }
            codes::REVERSE_GEOCODE => {
                let _latitude = data.read_double()?;
                let _longitude = data.read_double()?;
                let _max_results = data.read_int32()?;
                let _params = read_geocoder_params(data)?;
                let Some(callback) = data.read_strong_binder()? else {
                    return Err(
                        self.illegal_argument("getFromLocation: null IGeocodeListener".into())
                    );
                };
                {
                    let mut state = self.lock();
                    state.refs.hold(callback);
                    state.one_shot.push(callback);
                    state.pending.push(geocode_delivery(callback, Err(None)));
                }
                write_no_exception(reply);
                Ok(true)
            }
            codes::FORWARD_GEOCODE => {
                let _name = data.read_string16()?;
                let _lower_left_lat = data.read_double()?;
                let _lower_left_lng = data.read_double()?;
                let _upper_right_lat = data.read_double()?;
                let _upper_right_lng = data.read_double()?;
                let _max_results = data.read_int32()?;
                let _params = read_geocoder_params(data)?;
                let Some(callback) = data.read_strong_binder()? else {
                    return Err(
                        self.illegal_argument("getFromLocationName: null IGeocodeListener".into())
                    );
                };
                {
                    let mut state = self.lock();
                    state.refs.hold(callback);
                    state.one_shot.push(callback);
                    state.pending.push(geocode_delivery(callback, Err(None)));
                }
                write_no_exception(reply);
                Ok(true)
            }
            codes::GET_GNSS_CAPABILITIES => {
                write_no_exception(reply);
                reply.write_int32(1);
                reply.write_int32(0);
                reply.write_int32(0);
                reply.write_int32(0);
                reply.write_int32(0);
                reply.write_int32(0);
                Ok(true)
            }
            codes::GET_GNSS_YEAR_OF_HARDWARE => {
                write_no_exception(reply);
                reply.write_int32(0);
                Ok(true)
            }
            codes::GET_GNSS_HARDWARE_MODEL_NAME => {
                write_no_exception(reply);
                reply.write_string16("")?;
                Ok(true)
            }
            codes::GET_GNSS_ANTENNA_INFOS => {
                write_no_exception(reply);
                reply.write_int32(-1);
                Ok(true)
            }
            codes::GET_GNSS_BATCH_SIZE => {
                write_no_exception(reply);
                reply.write_int32(0);
                Ok(true)
            }
            codes::GET_GNSS_TIME_MILLIS => {
                write_no_exception(reply);
                reply.write_int32(0);
                Ok(true)
            }
            codes::SEND_EXTRA_COMMAND => {
                let _provider = data.read_string16()?;
                let _command = data.read_string16()?;
                let _extras_present = data.read_int32()?;
                write_no_exception(reply);
                reply.write_int32(0);
                Ok(true)
            }
            codes::HAS_PROVIDER => {
                let provider = data.read_string16()?.unwrap_or_default();
                write_no_exception(reply);
                reply.write_int32(i32::from(PROVIDERS.contains(&provider.as_str())));
                Ok(true)
            }
            codes::GET_ALL_PROVIDERS => {
                let names = ["fused", "gps", "network", "passive"];
                write_no_exception(reply);
                reply.write_string16_array(Some(&names))?;
                Ok(true)
            }
            codes::GET_PROVIDERS => {
                let _enabled_only = read_criteria_enabled_only(data)?;
                let names: [&str; 0] = [];
                write_no_exception(reply);
                reply.write_string16_array(Some(&names))?;
                Ok(true)
            }
            codes::GET_BEST_PROVIDER => {
                let _enabled_only = read_criteria_enabled_only(data)?;
                write_no_exception(reply);
                reply.write_string16_opt(None)?;
                Ok(true)
            }
            codes::IS_PROVIDER_ENABLED_FOR_USER => {
                // A phone with location off answers `false` for every provider.
                let _provider = data.read_string16()?;
                let _user = data.read_int32()?;
                write_no_exception(reply);
                reply.write_int32(0);
                Ok(true)
            }
            codes::IS_LOCATION_ENABLED_FOR_USER => {
                // A phone with location off answers `false` for every user.
                let _user = data.read_int32()?;
                write_no_exception(reply);
                reply.write_int32(0);
                Ok(true)
            }
            codes::SET_LOCATION_ENABLED_FOR_USER => Err(ServiceError::android(
                EX_SECURITY,
                "setLocationEnabledForUser requires WRITE_SECURE_SETTINGS; drive it with \
                 raydo_service_ctl {module: \"location\", op: \"set_location_enabled\"}"
                    .to_string(),
            )),
            codes::GET_PROVIDER_PROPERTIES => {
                let provider = data.read_string16()?.unwrap_or_else(|| "null".to_string());
                let Some(properties) = provider_properties(&provider) else {
                    return Err(ServiceError::android(
                        EX_ILLEGAL_ARGUMENT,
                        format!("provider \"{provider}\" does not exist"),
                    ));
                };
                write_no_exception(reply);
                write_provider_properties(reply, &properties);
                Ok(true)
            }
            codes::IS_PROVIDER_PACKAGE
            | codes::IS_EXTRA_LOCATION_CONTROLLER_PACKAGE_ENABLED
            | codes::IS_ADAS_GNSS_LOCATION_ENABLED_FOR_USER
            | codes::IS_AUTOMOTIVE_GNSS_SUSPENDED => {
                write_no_exception(reply);
                reply.write_int32(0);
                Ok(true)
            }
            codes::GET_PROVIDER_PACKAGES => {
                write_no_exception(reply);
                reply.write_string16_array(Some(&[]))?;
                Ok(true)
            }
            codes::GET_EXTRA_LOCATION_CONTROLLER_PACKAGE => {
                write_no_exception(reply);
                reply.write_string16_opt(None)?;
                Ok(true)
            }
            codes::GET_BACKGROUND_THROTTLING_WHITELIST => {
                write_no_exception(reply);
                reply.write_string16_array(Some(&[]))?;
                Ok(true)
            }
            codes::GET_IGNORE_SETTINGS_ALLOWLIST | codes::GET_ADAS_ALLOWLIST => {
                write_no_exception(reply);
                reply.write_int32(0);
                Ok(true)
            }
            _ => Err(ServiceError::UnsupportedAndroidApi {
                interface: DESCRIPTOR.to_string(),
                code,
                method: format!(
                    "{MODULE_ID}: the location module is not attached; the `location` name answers \
                     the disabled-device node (a phone with location off). Attach it: {}",
                    crate::module::attach_call(MODULE_ID, Profile::Scripted)
                ),
            }),
        }
    }

    fn provider_names(&self, enabled_only: bool) -> Vec<String> {
        let state = self.lock();
        if state.permission() == PermissionLevel::None {
            return Vec::new();
        }
        state
            .providers
            .keys()
            .filter(|name| !enabled_only || state.provider_enabled(name))
            .cloned()
            .collect()
    }

    fn lock(&self) -> MutexGuard<'_, LocationState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn security(&self, detail: &str) -> ServiceError {
        let mut state = self.lock();
        state.last_error = Some(detail.to_string());
        ServiceError::android(
            EX_SECURITY,
            format!(
                "{detail}: neither ACCESS_FINE_LOCATION nor ACCESS_COARSE_LOCATION was granted \
                 to this session (the launch config grants it: services: \
                 [{{id: \"location\", profile: \"scripted\", config: {{\"permissions\": \"fine\"}}}}])"
            ),
        )
    }

    fn check_permission(&self, what: &str) -> Result<()> {
        let level = self.lock().permission();
        if level == PermissionLevel::None {
            return Err(self.security(what));
        }
        Ok(())
    }

    fn illegal_argument(&self, detail: String) -> ServiceError {
        let mut state = self.lock();
        state.last_error = Some(detail.clone());
        ServiceError::android(EX_ILLEGAL_ARGUMENT, detail)
    }

    fn add_test_provider(
        &mut self,
        provider: String,
        properties: Option<ProviderProperties>,
        extra_attribution_tags: Vec<String>,
        package: String,
        attribution_tag: Option<String>,
    ) -> Result<()> {
        if !self.check_mock_location(&package)? {
            return Ok(());
        }
        let Some(properties) = properties else {
            return Err(self.illegal_argument("invalid null properties".into()));
        };
        if provider == "passive" {
            return Err(self.illegal_argument("Cannot mock the passive provider".into()));
        }
        let mut state = self.lock();
        let old_enabled = state.provider_enabled(&provider);
        {
            let entry = state
                .providers
                .entry(provider.clone())
                .or_insert_with(|| ProviderState {
                    enabled: false,
                    last: None,
                    last_elapsed_ns: 0,
                    real_properties: None,
                    mock: None,
                });
            entry.mock = Some(MockProviderState {
                allowed: false,
                properties,
                package,
                attribution_tag,
                extra_attribution_tags,
            });
        }
        apply_provider_transition(&mut state, &provider, old_enabled);
        drop(state);
        self.fire_pending();
        Ok(())
    }

    fn remove_test_provider(&mut self, provider: &str, package: &str) -> Result<()> {
        if !self.check_mock_location(package)? {
            return Ok(());
        }
        let mut state = self.lock();
        let Some(provider_state) = state.providers.get(provider) else {
            return Ok(());
        };
        if provider_state.mock.is_none() {
            return Ok(());
        }
        let old_enabled = state.provider_enabled(provider);
        let remove_manager = {
            let provider_state = state
                .providers
                .get_mut(provider)
                .expect("provider exists");
            provider_state.mock = None;
            if provider_state
                .last
                .as_ref()
                .is_some_and(|fix| fix.mock)
            {
                provider_state.last = None;
            }
            provider_state.real_properties.is_none()
        };
        if remove_manager {
            let mut removed_sinks = Vec::new();
            let mut kept = Vec::new();
            for registration in state.registrations.drain(..) {
                if registration.provider == provider {
                    removed_sinks.push(registration.sink);
                } else {
                    kept.push(registration);
                }
            }
            state.registrations = kept;
            for sink in removed_sinks {
                match sink {
                    Sink::Listener(id) | Sink::PendingIntent(id) => {
                        state.refs.release(id);
                    }
                    Sink::Current(_) => {}
                }
            }
            let mut waiting = Vec::new();
            for item in std::mem::take(&mut state.pending_current) {
                if item.1 == provider {
                    state.refs.release(item.0);
                    state.one_shot.retain(|id| *id != item.0);
                } else {
                    waiting.push(item);
                }
            }
            state.pending_current = waiting;
            state.providers.remove(provider);
        }
        apply_provider_transition(&mut state, provider, old_enabled);
        drop(state);
        self.fire_pending();
        Ok(())
    }

    fn set_test_provider_location(
        &mut self,
        provider: &str,
        location: Option<&crate::value::Parcelable>,
        package: &str,
    ) -> Result<()> {
        if !self.check_mock_location(package)? {
            return Ok(());
        }
        let fix = match location {
            Some(location) => mock_fix_from_location(location)?,
            None => None,
        };
        let Some(fix) = fix else {
            return Err(self.illegal_argument(
                "incomplete location object, missing timestamp or accuracy?".into(),
            ));
        };
        let check = {
            let state = self.lock();
            match state.providers.get(provider) {
                None => Err(format!("provider doesn't exist: {provider}")),
                Some(provider_state) if provider_state.mock.is_none() => {
                    Err(format!("{provider} provider is not a test provider"))
                }
                Some(_) => Ok(()),
            }
        };
        if let Err(detail) = check {
            return Err(self.illegal_argument(detail));
        }
        let mut state = self.lock();
        if !state.provider_enabled(provider) {
            return Ok(());
        }
        {
            let provider_state = state
                .providers
                .get_mut(provider)
                .expect("provider exists");
            provider_state.last = Some(fix.clone());
            provider_state.last_elapsed_ns = fix.elapsed_realtime_ns;
        }
        deliver_to_sinks(&mut state, provider, &fix);
        drop(state);
        self.fire_pending();
        Ok(())
    }

    fn set_test_provider_enabled(
        &mut self,
        provider: &str,
        enabled: bool,
        package: &str,
    ) -> Result<()> {
        if !self.check_mock_location(package)? {
            return Ok(());
        }
        let check = {
            let state = self.lock();
            match state.providers.get(provider) {
                None => Err(format!("provider doesn't exist: {provider}")),
                Some(provider_state) if provider_state.mock.is_none() => {
                    Err(format!("{provider} provider is not a test provider"))
                }
                Some(_) => Ok(()),
            }
        };
        if let Err(detail) = check {
            return Err(self.illegal_argument(detail));
        }
        let mut state = self.lock();
        let old_enabled = state.provider_enabled(provider);
        if let Some(mock) = state
            .providers
            .get_mut(provider)
            .and_then(|provider_state| provider_state.mock.as_mut())
        {
            mock.allowed = enabled;
        }
        apply_provider_transition(&mut state, provider, old_enabled);
        drop(state);
        self.fire_pending();
        Ok(())
    }

    /// Read `provider`, `LastLocationRequest`, `packageName`, `attributionTag`.
    fn read_last_location_args(&self, data: &mut Parcel) -> Result<(String, String)> {
        let provider = data.read_string16()?.unwrap_or_default();
        // `in LastLocationRequest request`: AIDL writes a parcelable argument as
        // `writeTypedObject`, i.e. an int32 presence word (1) before the body.
        let request_present = data.read_int32()?;
        if request_present == 0 {
            return Err(ServiceError::android(
                EX_ILLEGAL_ARGUMENT,
                "getLastLocation: null LastLocationRequest".to_string(),
            ));
        }
        // LastLocationRequest: three booleans.
        let _hidden_from_app_ops = data.read_int32()?;
        let _adas_gnss_bypass = data.read_int32()?;
        let _location_settings_ignored = data.read_int32()?;
        let package = data.read_string16()?.unwrap_or_default();
        // `@nullable String attributionTag` is a String16 in AIDL-generated code.
        let _attribution_tag = data.read_string16()?;
        Ok((provider, package))
    }

    /// Read a `LocationRequest` and return `(provider, min_interval_ms,
    /// interval_ms)`.
    fn read_location_request(data: &mut Parcel) -> Result<(String, i64, i64)> {
        // AIDL parcelable argument: int32 presence word, then the body.
        let request_present = data.read_int32()?;
        if request_present == 0 {
            return Err(ServiceError::android(
                EX_ILLEGAL_ARGUMENT,
                "null LocationRequest".to_string(),
            ));
        }
        let provider = data.read_string16()?.unwrap_or_default();
        let interval_ms = data.read_int64()?;
        let _quality = data.read_int32()?;
        let _expire_at = data.read_int64()?;
        let _duration = data.read_int64()?;
        let _max_updates = data.read_int32()?;
        let min_interval_ms = data.read_int64()?;
        let _min_update_distance = data.read_float()?;
        let _max_update_delay = data.read_int64()?;
        let _hide_from_app_ops = data.read_int32()?;
        let _adas_gnss_bypass = data.read_int32()?;
        let _bypass = data.read_int32()?;
        let _low_power = data.read_int32()?;
        // `WorkSource` is a typed object; the module does not act on it but must
        // consume its body or the listener binder that follows lands mid-object.
        skip_work_source(data)?;
        Ok((provider, min_interval_ms, interval_ms))
    }
}

/// Consume `WorkSource`'s parcel form (`WorkSource.writeToParcel`).
///
/// `LocationRequest.Builder` always builds a non-null `WorkSource` (an empty one
/// by default), so `writeTypedObject` writes `1` plus
/// `mNum`, `int[] mUids`, `String[] mNames` and the `WorkChain` list. An empty
/// WorkSource is 20 bytes; without skipping them every later argument is read
/// four bytes off and the listener binder looks like garbage.
fn skip_work_source(data: &mut Parcel) -> Result<()> {
    let present = data.read_int32()?;
    if present == 0 {
        return Ok(());
    }
    let _num = data.read_int32()?;
    // int[] mUids: `writeIntArray` writes -1 for null, else count + ints.
    let uids = data.read_int32()?;
    if uids > 0 {
        let bytes = (uids as usize)
            .checked_mul(4)
            .ok_or_else(|| ServiceError::BadRequest {
                interface: DESCRIPTOR.to_string(),
                method: "WorkSource".into(),
                detail: "uids count overflows".into(),
            })?;
        if bytes > data.remaining() {
            return Err(ServiceError::BadRequest {
                interface: DESCRIPTOR.to_string(),
                method: "WorkSource".into(),
                detail: format!("uids count {uids} exceeds the parcel"),
            });
        }
        data.set_data_position(data.data_position() + bytes);
    } else if uids < -1 {
        return Err(ServiceError::BadRequest {
            interface: DESCRIPTOR.to_string(),
            method: "WorkSource".into(),
            detail: format!("bad int[] length {uids}"),
        });
    }
    // String[] mNames: count + String16 each.
    let names = data.read_int32()?;
    for _ in 0..names.max(0) {
        let _ = data.read_string16()?;
    }
    // ArrayList<WorkChain>: -1 for null, else count + parcelables.
    let chains = data.read_int32()?;
    if chains > 0 {
        return Err(ServiceError::UnsupportedAndroidApi {
            interface: DESCRIPTOR.to_string(),
            code: codes::REGISTER_LOCATION_LISTENER,
            method: format!(
                "{MODULE_ID}: a LocationRequest carrying {chains} WorkChain(s) is not modelled; \
                 send a plain request"
            ),
        });
    }
    Ok(())
}

/// Publish the `location` `ServiceManager` name with its **off** node.
///
/// `core` calls this (see `core_module::FILLED_BY_MODULE`): a real device always
/// publishes `ILocationManager` (`Geocoder.isPresent()` dereferences it without a
/// null check), so the name must exist before any module is attached. The same
/// node is what [`LocationModule::attach`] fills, which is why the binder never
/// changes under a guest that cached the proxy.
pub fn install(host: &mut ServiceHost) {
    host.register_dynamic_named(SERVICE_NAME, DESCRIPTOR, Box::new(LocationService::off()));
}

impl ServiceObject for LocationService {
    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        _args: &[crate::value::Value],
    ) -> Result<CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: format!(
                "{MODULE_ID}: {} is not a decoded AIDL method; this node answers the raw wire form",
                method.name
            ),
        })
    }

    /// ADR-0029's `as_any_mut` seam: the `location` module fills the node
    /// `core` published through `ServiceHost::dynamic_object_mut`.
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != DESCRIPTOR {
            return Ok(false);
        }
        if !self.filled {
            // A detached (or never attached) node answers the disabled device
            // state on the very same binder: a guest that cached the proxy gets
            // the honest answer, never a stale success and never a dead handle.
            return self.off_transact(code, data, reply);
        }
        match code {
            // @nullable Location getLastLocation(String, LastLocationRequest,
            // String, String)
            codes::GET_LAST_LOCATION => {
                self.check_permission("getLastKnownLocation")?;
                let (provider, _package) = self.read_last_location_args(data)?;
                if !self.lock().providers.contains_key(provider.as_str()) {
                    return Err(self.illegal_argument(format!(
                        "invalid provider \"{provider}\": provider does not exist"
                    )));
                }
                let fix = self.lock().permitted_last(&provider);
                write_no_exception(reply);
                write_location_opt(reply, fix.as_ref())?;
            }
            // @nullable ICancellationSignal getCurrentLocation(String,
            // LocationRequest, ILocationCallback, String, String, String)
            codes::GET_CURRENT_LOCATION => {
                self.check_permission("getCurrentLocation")?;
                let provider = data.read_string16()?.unwrap_or_default();
                let (_request_provider, _min_interval, _interval) =
                    Self::read_location_request(data)?;
                let Some(callback) = data.read_strong_binder()? else {
                    return Err(
                        self.illegal_argument("getCurrentLocation: null ILocationCallback".into())
                    );
                };
                let _package = data.read_string16()?;
                let _attribution_tag = data.read_string16()?;
                let _listener_id = data.read_string16()?;
                if !self.lock().providers.contains_key(provider.as_str()) {
                    return Err(
                        self.illegal_argument(format!("provider \"{provider}\" does not exist"))
                    );
                }
                {
                    let mut state = self.lock();
                    match state.permitted_last(&provider) {
                        Some(fix) => {
                            // A cached fix answers immediately, exactly like a
                            // provider that already has one (the callback is
                            // one-shot and is never registered).
                            state.pending.push(current_delivery(callback, &fix));
                            state.record(&fix, "current");
                            state.refs.hold(callback);
                            state.one_shot.push(callback);
                        }
                        None => {
                            state.refs.hold(callback);
                            state.one_shot.push(callback);
                            state
                                .pending_current
                                .push((callback, provider.clone(), None))
                        }
                    }
                }
                // `@nullable ICancellationSignal`: this module answers null and
                // says so (`cancellation: "unsupported"` in the report). The
                // client's `CancellationSignal.setRemote(null)` is a no-op, so a
                // cancelled request still resolves on the next fix rather than
                // hanging.
                write_no_exception(reply);
                reply.write_int32(0);
            }
            // void registerLocationListener(String, LocationRequest,
            // ILocationListener, String, String, String)
            codes::REGISTER_LOCATION_LISTENER => {
                self.check_permission("requestLocationUpdates")?;
                let provider = data.read_string16()?.unwrap_or_default();
                let (_request_provider, min_interval_ms, interval_ms) =
                    Self::read_location_request(data)?;
                if std::env::var_os("RAYDO_LOCATION_DEBUG").is_some() {
                    eprintln!(
                        "RAYDO_LOCATION_DEBUG register: size={} pos={}",
                        data.data_size(),
                        data.data_position()
                    );
                }
                let Some(listener) = data.read_strong_binder()? else {
                    return Err(self.illegal_argument(
                        "registerLocationListener: null ILocationListener".into(),
                    ));
                };
                let package = data.read_string16()?.unwrap_or_default();
                let _attribution_tag = data.read_string16()?;
                let _listener_id = data.read_string16()?;
                if !self.lock().providers.contains_key(provider.as_str()) {
                    return Err(
                        self.illegal_argument(format!("provider \"{provider}\" does not exist"))
                    );
                }
                {
                    let mut state = self.lock();
                    state.registrations.retain(|registration| {
                        !matches!(registration.sink, Sink::Listener(existing) if existing == listener)
                    });
                    // A registration is a strong reference on the guest's
                    // listener: the host keeps its node alive until it is
                    // unregistered (a repeat registration is not a second one).
                    state.refs.hold(listener);
                    state.registrations.push(Registration {
                        sink: Sink::Listener(listener),
                        provider: provider.clone(),
                        package,
                        min_interval_ms,
                        interval_ms,
                        last_delivered: None,
                    });
                    // A registered listener also gets the provider's enabled
                    // state as a first callback: the framework's provider sends
                    // `onProviderEnabledChanged` when the registration is added
                    // (`LocationProviderManager.onProviderEnabledChanged`).
                    if let Some(enabled) = state
                        .providers
                        .get(provider.as_str())
                        .map(|_| state.provider_enabled(&provider))
                    {
                        state
                            .pending
                            .push(provider_delivery(listener, &provider, enabled));
                        state.provider_events.push(json!({
                            "provider": provider,
                            "enabled": enabled,
                            "reason": "registration",
                        }));
                    }
                    if let Some(fix) = state.permitted_last(&provider) {
                        state.pending.push(location_delivery(listener, &fix));
                        state.record(&fix, "listener");
                    }
                }
                write_no_exception(reply);
            }
            // void unregisterLocationListener(ILocationListener)
            codes::UNREGISTER_LOCATION_LISTENER => {
                let listener = data.read_strong_binder()?;
                let mut state = self.lock();
                state.registrations.retain(|registration| {
                    !matches!(registration.sink, Sink::Listener(existing) if Some(existing) == listener)
                });
                if let Some(listener) = listener {
                    // The registration the host held a reference for is gone.
                    state.refs.release(listener);
                }
                write_no_exception(reply);
            }
            // void registerLocationPendingIntent(String, LocationRequest,
            // PendingIntent, String, String)
            //
            // PIFILLIN: the registration is kept and every fix fires the app's
            // sender with a **fill-in** `Intent` carrying the `Location`, the
            // way the image's `LocationProviderManager$LocationPendingIntentTransport`
            // does (`results/handoff/MODLOC3/pending-intent-dex.txt`):
            // `deliverOnLocationChanged` builds `new Intent()`,
            // `putExtra("location", result.getLastLocation())` and sends it as
            // the fill-in of `IIntentSender.send`. The sender is the app's own
            // `PendingIntent` (a mutable broadcast/activity/service sender), so
            // `Intent.fillIn` merges the fix into the stored intent and the
            // broadcast reaches the app's receiver with the `"location"` extra.
            codes::REGISTER_LOCATION_PENDING_INTENT => {
                self.check_permission("requestLocationUpdates(PendingIntent)")?;
                let provider = data.read_string16()?.unwrap_or_default();
                let (_request_provider, min_interval_ms, interval_ms) =
                    Self::read_location_request(data)?;
                let pending_present = data.read_int32_lenient();
                let target = if pending_present != 0 {
                    data.read_strong_binder()?
                } else {
                    None
                };
                let package = data.read_string16()?.unwrap_or_default();
                let _attribution_tag = data.read_string16()?;
                let Some(sender) = target else {
                    return Err(self.illegal_argument(
                        "registerLocationPendingIntent: null PendingIntent".into(),
                    ));
                };
                if !self.lock().providers.contains_key(provider.as_str()) {
                    return Err(
                        self.illegal_argument(format!("provider \"{provider}\" does not exist"))
                    );
                }
                {
                    let mut state = self.lock();
                    // Re-registering the same sender replaces the previous
                    // record (`LocationManagerService.registerLocationPendingIntent`
                    // keys the transport by its `PendingIntent`).
                    state.registrations.retain(|registration| {
                        !matches!(registration.sink, Sink::PendingIntent(existing) if existing == sender)
                    });
                    state.registrations.push(Registration {
                        sink: Sink::PendingIntent(sender),
                        provider: provider.clone(),
                        package,
                        min_interval_ms,
                        interval_ms,
                        last_delivered: None,
                    });
                    // A `PendingIntent` registration is a reference on the
                    // sender, exactly like the `ILocationListener` form's is on
                    // the listener.
                    state.refs.hold(sender);
                    // The framework's provider reports the current enabled state
                    // to a transport that has just been added; the listener form
                    // already does this on registration, and the fill-in is the
                    // PendingIntent form's `onProviderEnabledChanged`.
                    let enabled = state.provider_enabled(&provider);
                    state.pending_fires.push(PendingFire {
                        sender,
                        fill_in: provider_enabled_fill_in(enabled),
                    });
                    state.provider_events.push(json!({
                        "provider": provider,
                        "enabled": enabled,
                        "reason": "registration",
                        "sink": "pending_intent",
                    }));
                }
                // The `providerEnabled` fill-in is delivered like a fix: after
                // the state lock, through the session's sender path.
                self.fire_pending();
                write_no_exception(reply);
            }
            // void unregisterLocationPendingIntent(PendingIntent)
            codes::UNREGISTER_LOCATION_PENDING_INTENT => {
                let present = data.read_int32_lenient();
                let target = if present != 0 {
                    data.read_strong_binder()?
                } else {
                    None
                };
                if let Some(sender) = target {
                    let mut state = self.lock();
                    state.registrations.retain(|registration| {
                        !matches!(registration.sink, Sink::PendingIntent(existing) if existing == sender)
                    });
                    state.refs.release(sender);
                }
                write_no_exception(reply);
            }
            // boolean isGeocodeAvailable()
            codes::IS_GEOCODE_AVAILABLE => {
                let available = self
                    .lock()
                    .geocoder
                    .as_ref()
                    .is_some_and(|script| script.present);
                write_no_exception(reply);
                reply.write_int32(i32::from(available));
            }
            // void getFromLocation(double, double, int, GeocoderParams,
            // IGeocodeListener) — the geocoder ABI the API-34 image ships.
            //
            // The `android-14.0.0_r75` AIDL replaced this with
            // `reverseGeocode(ReverseGeocodeRequest, IGeocodeCallback)`, but the
            // image's framework client (`Geocoder.getFromLocation(DDI
            // LGeocodeListener;)V` in the framework dex) still sends the
            // GeocoderParams form and reads `IGeocodeListener.onResults(String,
            // List<Address>)` (transaction 1). The image is what runs, so this is
            // the shape served; the transaction codes are the same.
            codes::REVERSE_GEOCODE => {
                let latitude = data.read_double()?;
                let longitude = data.read_double()?;
                let max_results = data.read_int32()?;
                let params = read_geocoder_params(data)?;
                let callback = data.read_strong_binder()?.ok_or_else(|| {
                    self.illegal_argument("getFromLocation: null IGeocodeListener".into())
                })?;
                let answers = {
                    let mut state = self.lock();
                    let answer = reverse_geocode(
                        state.geocoder.as_ref(),
                        latitude,
                        longitude,
                        max_results.max(1) as usize,
                    );
                    state.geocoder.as_mut().map(|script| {
                        script.calls.push(json!({
                            "op": "getFromLocation",
                            "lat": latitude,
                            "lng": longitude,
                            "max_results": max_results,
                            "language": params.language,
                            "country": params.country,
                            "variant": params.variant,
                            "package": params.package,
                            "results": answer.as_ref().map(|a| a.len()).unwrap_or(0),
                        }))
                    });
                    answer
                };
                let delivery = match answers {
                    Some(addresses) => geocode_delivery(callback, Ok(&addresses)),
                    // The framework's no-geocoder path: `onResults(null, null)`.
                    None => geocode_delivery(callback, Err(None)),
                };
                {
                    let mut state = self.lock();
                    // The geocode callback answers exactly once: a reference
                    // only until its delivery is on its way.
                    state.refs.hold(callback);
                    state.one_shot.push(callback);
                    state.pending.push(delivery);
                }
                write_no_exception(reply);
            }
            // void getFromLocationName(String, double, double, double, double,
            // int, GeocoderParams, IGeocodeListener)
            codes::FORWARD_GEOCODE => {
                let name = data.read_string16()?.unwrap_or_default();
                let _lower_left_lat = data.read_double()?;
                let _lower_left_lng = data.read_double()?;
                let _upper_right_lat = data.read_double()?;
                let _upper_right_lng = data.read_double()?;
                let max_results = data.read_int32()?;
                let params = read_geocoder_params(data)?;
                let callback = data.read_strong_binder()?.ok_or_else(|| {
                    self.illegal_argument("getFromLocationName: null IGeocodeListener".into())
                })?;
                let answers = {
                    let mut state = self.lock();
                    let answer = forward_geocode(
                        state.geocoder.as_ref(),
                        &name,
                        max_results.max(1) as usize,
                    );
                    state.geocoder.as_mut().map(|script| {
                        script.calls.push(json!({
                            "op": "getFromLocationName",
                            "name": name,
                            "max_results": max_results,
                            "language": params.language,
                            "country": params.country,
                            "variant": params.variant,
                            "package": params.package,
                            "results": answer.as_ref().map(|a| a.len()).unwrap_or(0),
                        }))
                    });
                    answer
                };
                let delivery = match answers {
                    Some(addresses) => geocode_delivery(callback, Ok(&addresses)),
                    None => geocode_delivery(callback, Err(None)),
                };
                {
                    let mut state = self.lock();
                    state.refs.hold(callback);
                    state.one_shot.push(callback);
                    state.pending.push(delivery);
                }
                write_no_exception(reply);
            }
            // boolean hasProvider(String)
            codes::HAS_PROVIDER => {
                let provider = data.read_string16()?.unwrap_or_default();
                let has = self.lock().providers.contains_key(provider.as_str());
                write_no_exception(reply);
                reply.write_int32(i32::from(has));
            }
            // List<String> getAllProviders()
            codes::GET_ALL_PROVIDERS => {
                let names: Vec<String> = self.lock().providers.keys().cloned().collect();
                let refs: Vec<&str> = names.iter().map(String::as_str).collect();
                write_no_exception(reply);
                reply.write_string16_array(Some(&refs))?;
            }
            // List<String> getProviders(Criteria, boolean)
            codes::GET_PROVIDERS => {
                let enabled_only = read_criteria_enabled_only(data)?;
                let names = self.provider_names(enabled_only);
                let refs: Vec<&str> = names.iter().map(String::as_str).collect();
                write_no_exception(reply);
                reply.write_string16_array(Some(&refs))?;
            }
            // String getBestProvider(Criteria, boolean)
            codes::GET_BEST_PROVIDER => {
                let enabled_only = read_criteria_enabled_only(data)?;
                let names = self.provider_names(enabled_only);
                let best = if names.iter().any(|name| name == "fused") {
                    Some("fused".to_string())
                } else if names.iter().any(|name| name == "gps") {
                    Some("gps".to_string())
                } else if names.iter().any(|name| name == "network") {
                    Some("network".to_string())
                } else {
                    names.first().cloned()
                };
                write_no_exception(reply);
                match best {
                    Some(name) => reply.write_string16(&name)?,
                    None => reply.write_string16_opt(None)?,
                }
            }
            codes::GET_PROVIDER_PROPERTIES => {
                let provider = data.read_string16()?.unwrap_or_else(|| "null".to_string());
                let properties = self
                    .lock()
                    .providers
                    .get(&provider)
                    .and_then(ProviderState::properties)
                    .cloned();
                let Some(properties) = properties else {
                    return Err(self.illegal_argument(format!(
                        "provider \"{provider}\" does not exist"
                    )));
                };
                write_no_exception(reply);
                write_provider_properties(reply, &properties);
            }
            // boolean isProviderEnabledForUser(String, int)
            codes::IS_PROVIDER_ENABLED_FOR_USER => {
                let provider = data.read_string16()?.unwrap_or_default();
                let _user = data.read_int32()?;
                let enabled = self.lock().provider_enabled(&provider);
                write_no_exception(reply);
                reply.write_int32(i32::from(enabled));
            }
            // boolean isLocationEnabledForUser(int)
            codes::IS_LOCATION_ENABLED_FOR_USER => {
                let _user = data.read_int32()?;
                let enabled = self.lock().location_enabled;
                write_no_exception(reply);
                reply.write_int32(i32::from(enabled));
            }
            // void setLocationEnabledForUser(boolean, int) — system API the
            // framework enforces WRITE_SECURE_SETTINGS for; this module only
            // accepts it from the control channel, so a guest call is refused
            // rather than silently changing the session's state.
            codes::SET_LOCATION_ENABLED_FOR_USER => {
                return Err(ServiceError::android(
                    EX_SECURITY,
                    "setLocationEnabledForUser requires WRITE_SECURE_SETTINGS; drive it with \
                     raydo_service_ctl {module: \"location\", op: \"set_location_enabled\"}"
                        .to_string(),
                ));
            }
            codes::ADD_TEST_PROVIDER => {
                let provider = data.read_string16()?.unwrap_or_default();
                let properties_present = data.read_int32()?;
                let properties = if properties_present == 0 {
                    None
                } else {
                    Some(read_provider_properties(data)?)
                };
                let extra_attribution_tags = data
                    .read_string16_array()?
                    .unwrap_or_default()
                    .into_iter()
                    .map(|tag| tag.unwrap_or_default())
                    .collect::<Vec<_>>();
                let package = data.read_string16()?.unwrap_or_default();
                let attribution_tag = data.read_string16()?;
                self.add_test_provider(
                    provider,
                    properties,
                    extra_attribution_tags,
                    package,
                    attribution_tag,
                )?;
                write_no_exception(reply);
            }
            codes::REMOVE_TEST_PROVIDER => {
                let provider = data.read_string16()?.unwrap_or_default();
                let package = data.read_string16()?.unwrap_or_default();
                let _attribution_tag = data.read_string16()?;
                self.remove_test_provider(&provider, &package)?;
                write_no_exception(reply);
            }
            codes::SET_TEST_PROVIDER_LOCATION => {
                let provider = data.read_string16()?.unwrap_or_default();
                let location_present = data.read_int32()?;
                let location = if location_present == 0 {
                    None
                } else {
                    Some(read_location_value(data)?)
                };
                let package = data.read_string16()?.unwrap_or_default();
                let _attribution_tag = data.read_string16()?;
                self.set_test_provider_location(&provider, location.as_ref(), &package)?;
                write_no_exception(reply);
            }
            codes::SET_TEST_PROVIDER_ENABLED => {
                let provider = data.read_string16()?.unwrap_or_default();
                let enabled = data.read_int32()? != 0;
                let package = data.read_string16()?.unwrap_or_default();
                let _attribution_tag = data.read_string16()?;
                self.set_test_provider_enabled(&provider, enabled, &package)?;
                write_no_exception(reply);
            }
            // List<GnssAntennaInfo> getGnssAntennaInfos() — no GNSS hardware.
            codes::GET_GNSS_ANTENNA_INFOS => {
                // A null typed list is `-1` (`Parcel.writeTypedList(null)`), which
                // is what a device without antenna info reports.
                write_no_exception(reply);
                reply.write_int32(-1);
            }
            // int getGnssYearOfHardware()
            codes::GET_GNSS_YEAR_OF_HARDWARE => {
                write_no_exception(reply);
                reply.write_int32(0);
            }
            // String getGnssHardwareModelName()
            codes::GET_GNSS_HARDWARE_MODEL_NAME => {
                write_no_exception(reply);
                reply.write_string16("")?;
            }
            // void sendExtraCommand(String, String, inout Bundle): no provider
            // has an extra command to run, and the Bundle is left unchanged.
            codes::SEND_EXTRA_COMMAND => {
                let _provider = data.read_string16()?;
                let _command = data.read_string16()?;
                let _extras_present = data.read_int32()?;
                write_no_exception(reply);
                reply.write_int32(0);
            }
            // void requestListenerFlush(String, ILocationListener, int): the
            // scripted feed has no batch to flush, and the framework's flush
            // contract is "answer onFlushComplete". Refuse instead of claiming a
            // flush that never happened.
            codes::REQUEST_LISTENER_FLUSH => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: DESCRIPTOR.to_string(),
                    code,
                    method: format!(
                        "{MODULE_ID}: requestListenerFlush has no scripted batch to flush"
                    ),
                });
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        let mut state = self.lock();
        let deliveries = std::mem::take(&mut state.pending);
        // The one-shot callbacks in this batch are about to be delivered, so
        // their reference is dropped now (one turn: the delivery is queued
        // before the release is reported, and the peer sends deliveries before
        // reference frames).
        for id in std::mem::take(&mut state.one_shot) {
            state.refs.release(id);
        }
        deliveries
    }

    fn drain_retained(&mut self) -> Vec<BinderId> {
        self.lock().refs.drain_retained()
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        self.lock().refs.drain_released()
    }

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        self.lock().refs.release_all()
    }

    /// The instant the playing track's next point is due (`None` = nothing is
    /// scheduled, so the peer sleeps until the guest speaks).
    fn next_delivery_deadline(&self) -> Option<Instant> {
        self.lock().track.as_ref().map(|track| track.next_due)
    }

    /// Deliver every track point whose deadline has passed at `now` and move the
    /// schedule forward by one interval per point.
    ///
    /// The peer calls this from its idle turn ([`ServiceHost::take_timed_deliveries`])
    /// exactly at the deadline it slept until, so a scripted fix arrives on time
    /// instead of up to a poll late. A wakeup that is late by several intervals
    /// (a busy guest) delivers each missed point in order rather than collapsing
    /// them, which is what a real provider does.
    fn advance_timed(&mut self, now: Instant) {
        let stamp = self.stamp.clone();
        {
            let mut state = self.lock();
            let clock_offset_ms = state.clock_offset_ms.load(Ordering::Relaxed);
            loop {
                let Some(track) = state.track.as_mut() else {
                    break;
                };
                if track.next_due > now {
                    break;
                }
                let index =
                    usize::try_from(track.delivered).unwrap_or(0) % track.points.len().max(1);
                let Some(mut fix) = track.points.get(index).cloned() else {
                    state.track = None;
                    break;
                };
                fix.time_ms = now_stamp().0.saturating_add(clock_offset_ms);
                let interval = track.interval;
                let repeat = track.repeat;
                let total = track.points.len();
                track.next_due += interval;
                deliver_to_registrations(&mut state, &stamp, fix);
                let done = {
                    let track = state.track.as_mut().expect("the track is still playing");
                    track.delivered += 1;
                    !repeat && usize::try_from(track.delivered).unwrap_or(0) >= total
                };
                if done {
                    state.track = None;
                    break;
                }
            }
        }
        // `PendingIntent` registrations fire after the state lock is released.
        self.fire_pending();
    }
}

/// `LocationManagerService.reverseGeocode`: nearest scripted place within its
/// radius, or `None` for the framework's no-geocoder path.
#[must_use]
pub fn reverse_geocode(
    script: Option<&GeocoderScript>,
    latitude: f64,
    longitude: f64,
    max_results: usize,
) -> Option<Vec<AddressRecord>> {
    let script = script?;
    if !script.present {
        return None;
    }
    let mut best: Option<(&ScriptedPlace, f64)> = None;
    for place in &script.places {
        let distance = distance_m(latitude, longitude, place.latitude, place.longitude);
        let radius = if place.max_distance_m > 0.0 {
            place.max_distance_m
        } else {
            1000.0
        };
        if distance <= radius && best.map(|(_, d)| distance < d).unwrap_or(true) {
            best = Some((place, distance));
        }
    }
    Some(
        best.map(|(place, _)| place.addresses.clone())
            .unwrap_or_default()
            .into_iter()
            .take(max_results)
            .collect(),
    )
}

/// `LocationManagerService.forwardGeocode`: name lookup, or `None` for the
/// framework's no-geocoder path.
#[must_use]
pub fn forward_geocode(
    script: Option<&GeocoderScript>,
    name: &str,
    max_results: usize,
) -> Option<Vec<AddressRecord>> {
    let script = script?;
    if !script.present {
        return None;
    }
    let key = name.trim().to_lowercase();
    let addresses = script
        .by_name
        .iter()
        .find(|(candidate, _)| candidate.to_lowercase() == key)
        .map(|(_, addresses)| addresses.clone())
        .unwrap_or_default();
    Some(addresses.into_iter().take(max_results).collect())
}

/// Great-circle distance in metres (haversine).
#[must_use]
pub fn distance_m(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    const R: f64 = 6_371_000.0;
    let (phi1, phi2) = (lat1.to_radians(), lat2.to_radians());
    let dphi = (lat2 - lat1).to_radians();
    let dlambda = (lon2 - lon1).to_radians();
    let a = (dphi / 2.0).sin().powi(2) + phi1.cos() * phi2.cos() * (dlambda / 2.0).sin().powi(2);
    2.0 * R * a.sqrt().asin()
}

// Control op parsing helpers -------------------------------------------------

fn require_f64(args: &Value, key: &str) -> Result<f64> {
    args.get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| ServiceError::ModuleRejected {
            module: MODULE_ID,
            detail: format!("op needs a numeric `{key}`, got {args}"),
        })
}

fn optional_f32(args: &Value, key: &str) -> Result<Option<f32>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            value
                .as_f64()
                .map(|v| Some(v as f32))
                .ok_or_else(|| ServiceError::ModuleRejected {
                    module: MODULE_ID,
                    detail: format!("`{key}` must be a number, got {value}"),
                })
        }
    }
}

fn optional_f64(args: &Value, key: &str) -> Result<Option<f64>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_f64()
            .map(Some)
            .ok_or_else(|| ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!("`{key}` must be a number, got {value}"),
            }),
    }
}

fn apply_initial_fix(state: &mut LocationState, initial: &InitialFix) {
    match initial {
        InitialFix::Default => {
            let clock_offset_ms = state.clock_offset_ms.load(Ordering::Relaxed);
            for name in PROVIDERS {
                if let Some(provider) = state.providers.get_mut(name) {
                    let mut fix =
                        Fix::now(name, DEFAULT_LATITUDE, DEFAULT_LONGITUDE, DEFAULT_ACCURACY);
                    fix.time_ms = fix.time_ms.saturating_add(clock_offset_ms);
                    provider.last = Some(fix);
                }
            }
        }
        InitialFix::None => {
            for provider in state.providers.values_mut() {
                provider.last = None;
            }
        }
        InitialFix::Custom(fix) => {
            for provider in state.providers.values_mut() {
                provider.last = None;
            }
            if let Some(provider) = state.providers.get_mut(fix.provider.as_str()) {
                provider.last = Some(fix.clone());
            }
        }
    }
}

fn initial_fix_from_config(config: &ModuleConfig, clock_offset_ms: i64) -> Result<InitialFix> {
    match config.get("initial") {
        None => Ok(InitialFix::Default),
        Some(Value::Null) => Ok(InitialFix::None),
        Some(Value::String(text)) if text == "none" => Ok(InitialFix::None),
        Some(initial) => Ok(InitialFix::Custom(fix_from_json(initial, "gps", clock_offset_ms)?)),
    }
}

/// Build a [`Fix`] from a control payload, stamped with the guest's wall clock.
fn fix_from_json(args: &Value, default_provider: &str, clock_offset_ms: i64) -> Result<Fix> {
    let latitude = require_f64(args, "lat")?;
    let longitude = require_f64(args, "lng")?;
    if !(-90.0..=90.0).contains(&latitude) {
        return Err(ServiceError::ModuleRejected {
            module: MODULE_ID,
            detail: format!("`lat` must be within -90..90, got {latitude}"),
        });
    }
    if !(-180.0..=180.0).contains(&longitude) {
        return Err(ServiceError::ModuleRejected {
            module: MODULE_ID,
            detail: format!("`lng` must be within -180..180, got {longitude}"),
        });
    }
    let provider = args
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or(default_provider)
        .to_string();
    if !PROVIDERS.contains(&provider.as_str()) {
        return Err(ServiceError::ModuleRejected {
            module: MODULE_ID,
            detail: format!(
                "unknown provider {provider:?}; this module has {}",
                PROVIDERS.join(", ")
            ),
        });
    }
    let (time_ms, elapsed_realtime_ns) = now_stamp();
    Ok(Fix {
        provider,
        latitude,
        longitude,
        accuracy: args
            .get("accuracy")
            .and_then(Value::as_f64)
            .map(|v| v as f32)
            .unwrap_or(5.0),
        altitude: optional_f64(args, "altitude")?,
        speed: optional_f32(args, "speed")?,
        bearing: optional_f32(args, "bearing")?,
        time_ms: time_ms.saturating_add(clock_offset_ms),
        elapsed_realtime_ns,
        mock: args.get("mock").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// Parse one `Address` from JSON (the control payload).
fn address_from_json(value: &Value) -> Result<AddressRecord> {
    let string = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
    let lines = value
        .get("lines")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Ok(AddressRecord {
        language: string("language").unwrap_or_else(|| "en".into()),
        country: string("country").unwrap_or_else(|| "US".into()),
        lines,
        feature_name: string("feature_name"),
        admin_area: string("admin_area"),
        sub_admin_area: string("sub_admin_area"),
        locality: string("locality"),
        sub_locality: string("sub_locality"),
        thoroughfare: string("thoroughfare"),
        sub_thoroughfare: string("sub_thoroughfare"),
        premises: string("premises"),
        postal_code: string("postal_code"),
        country_code: string("country_code"),
        country_name: string("country_name"),
        latitude: value.get("latitude").and_then(Value::as_f64),
        longitude: value.get("longitude").and_then(Value::as_f64),
        phone: string("phone"),
        url: string("url"),
    })
}

/// Parse a `set_geocoder` payload.
fn geocoder_from_json(args: &Value) -> Result<GeocoderScript> {
    let mut script = GeocoderScript {
        present: args.get("present").and_then(Value::as_bool).unwrap_or(true),
        ..GeocoderScript::default()
    };
    if let Some(places) = args.get("places").and_then(Value::as_array) {
        for place in places {
            let addresses = place
                .get("addresses")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(address_from_json)
                        .collect::<Result<Vec<_>>>()
                })
                .transpose()?
                .unwrap_or_default();
            script.places.push(ScriptedPlace {
                latitude: require_f64(place, "lat")?,
                longitude: require_f64(place, "lng")?,
                max_distance_m: place
                    .get("max_distance_m")
                    .and_then(Value::as_f64)
                    .unwrap_or(1000.0),
                addresses,
            });
        }
    }
    if let Some(by_name) = args.get("by_name").and_then(Value::as_object) {
        for (name, addresses) in by_name {
            let addresses = addresses
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .map(address_from_json)
                        .collect::<Result<Vec<_>>>()
                })
                .transpose()?
                .unwrap_or_default();
            script.by_name.insert(name.clone(), addresses);
        }
    }
    Ok(script)
}

impl Module for LocationModule {
    fn manifest(&self) -> &'static ModuleManifest {
        manifest_ref()
    }

    fn attach(
        &mut self,
        host: &mut ServiceHost,
        profile: Profile,
        config: &ModuleConfig,
    ) -> Result<()> {
        if !matches!(profile, Profile::Stub | Profile::Scripted) {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!(
                    "{profile} is not implemented: a sandbox has no GPS, no network \
                     trilateration and no geocoder backend; use `stub` or `scripted`"
                ),
            });
        }
        let location_enabled = config
            .get("location_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let permission = match config.string("permissions") {
            Some(text) => {
                PermissionLevel::parse(text).ok_or_else(|| ServiceError::ModuleRejected {
                    module: MODULE_ID,
                    detail: format!("`permissions` is {text:?}; use one of none, coarse, fine"),
                })?
            }
            // The launch config grants the manifest's location permissions until
            // the permissions module exists; `fine` is what a fixture that
            // declares ACCESS_FINE_LOCATION gets.
            None => PermissionLevel::Fine,
        };
        let mut state = LocationState::enabled(location_enabled, permission);
        state.profile = Some(profile);
        state.clock_offset_ms = Arc::clone(host.guest_clock_offset_ms());
        let enabled_providers = config.string_array("providers");
        if !enabled_providers.is_empty() {
            for name in &enabled_providers {
                if !PROVIDERS.contains(&name.as_str()) {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!(
                            "config.providers names unknown provider {name:?}; this module has {}",
                            PROVIDERS.join(", ")
                        ),
                    });
                }
                if let Some(provider) = state.providers.get_mut(name.as_str()) {
                    provider.enabled = true;
                }
            }
            for provider in state.providers.values_mut() {
                provider.enabled = false;
            }
            for name in &enabled_providers {
                if let Some(provider) = state.providers.get_mut(name.as_str()) {
                    provider.enabled = true;
                }
            }
        }
        if let Some(geocoder) = config.get("geocoder") {
            state.geocoder = Some(geocoder_from_json(geocoder)?);
        }
        let initial_fix = initial_fix_from_config(
            config,
            state.clock_offset_ms.load(Ordering::Relaxed),
        )?;
        apply_initial_fix(&mut state, &initial_fix);
        // The attached state replaces the module's own, so a second attach
        // always starts from the config (never from a stale session).
        let state = Arc::new(Mutex::new(state));
        let stamp = Stamp::new();
        // ADR-0029 note (MODSENS): the node is `core`'s. Fill it in place, so the
        // binder a guest's `LocationManager` already holds keeps working across
        // the hot attach (and a detach empties it in place instead of freeing
        // it, which would leave the guest with a dead handle).
        if host.dynamic_object_mut(DESCRIPTOR).is_none() {
            // A host without `core` (the conformance kit builds one for `core`
            // itself) has no node yet: publish the off node first, then fill it.
            install(host);
        }
        let appops = match host.appops_state() {
            Some(state) => state,
            None => {
                let state = Arc::new(Mutex::new(crate::declared::AppOpsState::new()));
                host.set_appops_state(Arc::clone(&state));
                state
            }
        };
        let permissions = match host.permission_store() {
            Some(store) => store,
            None => {
                let store = Arc::new(Mutex::new(crate::permissions::PermissionStore::new()));
                host.set_permission_store(Arc::clone(&store));
                store
            }
        };
        let fire = host.pending_intent_fire();
        let service = host
            .dynamic_object_mut(DESCRIPTOR)
            .and_then(|object| object.as_any_mut())
            .and_then(|any| any.downcast_mut::<LocationService>())
            .ok_or_else(|| ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: "the host has no LocationService node for `location`; `core` \
                         publishes it and must be attached first"
                    .into(),
            })?;
        service.fill(
            Arc::clone(&state),
            stamp.clone(),
            fire.clone(),
            appops,
            permissions,
        );
        self.state = state;
        self.last_stamp = stamp;
        self.fire = fire;
        self.profile = profile;
        self.initial_fix = initial_fix;
        Ok(())
    }

    fn detach(&mut self, host: &mut ServiceHost) -> Result<()> {
        self.stop_track();
        // Every listener this module rooted is released before the node empties
        // itself: the guest may be alive for the rest of the session, and a
        // registration the host no longer holds must not keep the node rooted.
        host.release_object_refs(DESCRIPTOR);
        {
            let mut state = self.lock();
            state.pending.clear();
            state.pending_fires.clear();
            state.registrations.clear();
            state.pending_current.clear();
            state.track = None;
        }
        // Empty the node `core` published: the same binder answers the disabled
        // device state again, so a guest holding the proxy sees the honest
        // answer (a re-registration would free the binder and hand the guest a
        // stale handle instead).
        if let Some(service) = host
            .dynamic_object_mut(DESCRIPTOR)
            .and_then(|object| object.as_any_mut())
            .and_then(|any| any.downcast_mut::<LocationService>())
        {
            service.empty();
        }
        self.state = Arc::new(Mutex::new(LocationState::default()));
        self.last_stamp = Stamp::new();
        self.fire = None;
        self.profile = Profile::Off;
        self.initial_fix = InitialFix::Default;
        Ok(())
    }

    fn control(&mut self, _host: &mut ServiceHost, op: &str, args: &Value) -> Result<Value> {
        if !self.profile.is_attached() {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!("module is off, so {op:?} was not applied"),
            });
        }
        let clock_offset_ms = self.lock().clock_offset_ms.load(Ordering::Relaxed);
        match op {
            "set_location" => {
                let fix = fix_from_json(args, "gps", clock_offset_ms)?;
                let stored = {
                    let mut state = self.lock();
                    if !state.providers.contains_key(fix.provider.as_str()) {
                        return Err(ServiceError::ModuleRejected {
                            module: MODULE_ID,
                            detail: format!("provider {:?} does not exist", fix.provider),
                        });
                    }
                    let enabled = state.provider_enabled(&fix.provider);
                    let location_enabled = state.location_enabled;
                    let delivered =
                        deliver_to_registrations(&mut state, &self.last_stamp, fix.clone());
                    let stored = state
                        .providers
                        .get(fix.provider.as_str())
                        .and_then(|p| p.last.clone());
                    (delivered, stored, enabled, location_enabled)
                };
                let (delivered, stored, enabled, location_enabled) = stored;
                let fired = self.fire_pending()?;
                Ok(json!({
                    "provider": fix.provider,
                    "lat": fix.latitude,
                    "lng": fix.longitude,
                    "accuracy": fix.accuracy,
                    "stored": stored.is_some(),
                    "provider_enabled": enabled,
                    "location_enabled": location_enabled,
                    "delivered": delivered,
                    "pending_intent_fires": fired,
                }))
            }
            "play_track" => {
                let interval_ms = args
                    .get("interval_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(1000)
                    .max(1);
                let repeat = args.get("loop").and_then(Value::as_bool).unwrap_or(false);
                let default_provider = args
                    .get("provider")
                    .and_then(Value::as_str)
                    .unwrap_or("gps");
                let points = args
                    .get("points")
                    .and_then(Value::as_array)
                    .ok_or_else(|| ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!("play_track needs `points: [...]`, got {args}"),
                    })?;
                if points.is_empty() {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: "play_track needs at least one point".into(),
                    });
                }
                let mut fixes = Vec::new();
                for point in points {
                    fixes.push(fix_from_json(point, default_provider, clock_offset_ms)?);
                }
                let label = args
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or("track")
                    .to_string();
                self.stop_track();
                // A schedule, not a thread: the first point is one interval out
                // and the peer's deadline wakeup (`ServiceObject::advance_timed`)
                // delivers it. `next_due` is what the peer sleeps until.
                let track = Track {
                    label: label.clone(),
                    points: fixes.clone(),
                    interval: Duration::from_millis(interval_ms),
                    repeat,
                    delivered: 0,
                    next_due: Instant::now() + Duration::from_millis(interval_ms),
                };
                self.lock().track = Some(track);
                Ok(json!({
                    "track": label,
                    "points": fixes.len(),
                    "interval_ms": interval_ms,
                    "loop": repeat,
                }))
            }
            "stop_track" => {
                self.stop_track();
                let stopped = self.lock().track.take().is_some();
                Ok(json!({"stopped": stopped}))
            }
            "set_provider_enabled" => {
                let provider = args
                    .get("provider")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!("set_provider_enabled needs `provider`, got {args}"),
                    })?
                    .to_string();
                let enabled = args
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!("set_provider_enabled needs `enabled`, got {args}"),
                    })?;
                let mut state = self.lock();
                let Some(provider_state) = state.providers.get_mut(provider.as_str()) else {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!(
                            "unknown provider {provider:?}; this module has {}",
                            PROVIDERS.join(", ")
                        ),
                    });
                };
                provider_state.enabled = enabled;
                let effective = state.provider_enabled(&provider);
                let sinks: Vec<BinderId> = state
                    .registrations
                    .iter()
                    .filter(|registration| registration.provider == provider)
                    .filter_map(|registration| match registration.sink {
                        Sink::Listener(binder) => Some(binder),
                        Sink::Current(_) | Sink::PendingIntent(_) => None,
                    })
                    .collect();
                for sink in &sinks {
                    state
                        .pending
                        .push(provider_delivery(*sink, &provider, effective));
                }
                let senders: Vec<BinderId> = state
                    .registrations
                    .iter()
                    .filter(|registration| registration.provider == provider)
                    .filter_map(|registration| match registration.sink {
                        Sink::PendingIntent(sender) => Some(sender),
                        Sink::Listener(_) | Sink::Current(_) => None,
                    })
                    .collect();
                // `deliverOnProviderEnabledChanged`: `putExtra("providerEnabled",
                // enabled)` as the fill-in of the registration's sender.
                for sender in &senders {
                    state.pending_fires.push(PendingFire {
                        sender: *sender,
                        fill_in: provider_enabled_fill_in(effective),
                    });
                }
                state.provider_events.push(json!({
                    "provider": provider,
                    "enabled": effective,
                    "configured": enabled,
                    "listeners": sinks.len(),
                    "pending_intents": senders.len(),
                }));
                drop(state);
                let fired = self.fire_pending()?;
                Ok(json!({
                    "provider": provider,
                    "enabled": effective,
                    "configured": enabled,
                    "listeners_notified": sinks.len(),
                    "pending_intent_fires": fired,
                }))
            }
            "set_location_enabled" => {
                let enabled = args
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!("set_location_enabled needs `enabled`, got {args}"),
                    })?;
                let mut state = self.lock();
                state.location_enabled = enabled;
                let changes: Vec<(String, bool)> = state
                    .providers
                    .keys()
                    .map(|name| (name.clone(), state.provider_enabled(name)))
                    .collect();
                let mut notified = 0usize;
                for (name, effective) in changes {
                    let sinks: Vec<BinderId> = state
                        .registrations
                        .iter()
                        .filter(|registration| registration.provider == name)
                        .filter_map(|registration| match registration.sink {
                            Sink::Listener(binder) => Some(binder),
                            Sink::Current(_) | Sink::PendingIntent(_) => None,
                        })
                        .collect();
                    for sink in &sinks {
                        state
                            .pending
                            .push(provider_delivery(*sink, &name, effective));
                    }
                    notified += sinks.len();
                    let senders: Vec<BinderId> = state
                        .registrations
                        .iter()
                        .filter(|registration| registration.provider == name)
                        .filter_map(|registration| match registration.sink {
                            Sink::PendingIntent(sender) => Some(sender),
                            Sink::Listener(_) | Sink::Current(_) => None,
                        })
                        .collect();
                    for sender in &senders {
                        state.pending_fires.push(PendingFire {
                            sender: *sender,
                            fill_in: provider_enabled_fill_in(effective),
                        });
                    }
                    state.provider_events.push(json!({
                        "provider": name,
                        "enabled": effective,
                        "reason": "location_setting",
                        "pending_intents": senders.len(),
                    }));
                }
                drop(state);
                let fired = self.fire_pending()?;
                Ok(json!({
                    "location_enabled": enabled,
                    "listeners_notified": notified,
                    "pending_intent_fires": fired,
                }))
            }
            "set_permission" => {
                let level = args
                    .get("level")
                    .and_then(Value::as_str)
                    .and_then(PermissionLevel::parse)
                    .ok_or_else(|| ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!(
                            "set_permission needs `level: fine|coarse|none`, got {args}"
                        ),
                    })?;
                self.lock().permission = Some(level);
                Ok(json!({"permission": level.as_str()}))
            }
            "set_geocoder" => {
                let script = geocoder_from_json(args)?;
                let present = script.present;
                let places = script.places.len();
                let names = script.by_name.len();
                self.lock().geocoder = Some(script);
                Ok(json!({"present": present, "places": places, "names": names}))
            }
            "delivered" => Ok(self.delivered_json()),
            "reset" => {
                let initial_fix = self.initial_fix.clone();
                let mut state = self.lock();
                state.delivered.clear();
                state.delivered_count = 0;
                state.geocoder = None;
                apply_initial_fix(&mut state, &initial_fix);
                Ok(json!({"reset": true}))
            }
            other => Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!(
                    "unknown control op {other:?}; this module implements {}",
                    CONTROL_OPS
                        .iter()
                        .map(|op| op.name)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }),
        }
    }

    fn report(&self) -> ModuleReport {
        let manifest = manifest_ref();
        let mut report = ModuleReport::of(manifest, self.profile);
        if !self.profile.is_attached() {
            return report;
        }
        let state = self.lock();
        let last = state.last_delivered();
        let last_text = last
            .map(|row| {
                format!(
                    "last {} lat {} lng {}",
                    row.get("provider").and_then(Value::as_str).unwrap_or("?"),
                    row.get("lat").and_then(Value::as_f64).unwrap_or(0.0),
                    row.get("lng").and_then(Value::as_f64).unwrap_or(0.0)
                )
            })
            .unwrap_or_else(|| "no fix delivered yet".into());
        let mut provider_rows: Vec<String> = PROVIDERS
            .iter()
            .map(|name| format!("{name}={}", state.provider_enabled(name)))
            .collect();
        for name in state.providers.keys() {
            if !PROVIDERS.contains(&name.as_str()) {
                provider_rows.push(format!("{name}={}", state.provider_enabled(name)));
            }
        }
        report.reason = Some(format!(
            "{} profile: scripted providers ({}), location setting {}, permission {}, \
             {} register(s), {} fix(es) delivered to the app ({last_text}); geocoder {}",
            self.profile,
            provider_rows.join(","),
            if state.location_enabled { "on" } else { "off" },
            state.permission().as_str(),
            state.registrations.len(),
            state.delivered_count,
            match state.geocoder.as_ref() {
                Some(script) if script.present => "scripted",
                Some(_) => "not present",
                None => "not present (framework no-geocoder path)",
            }
        ));
        if let Some(error) = &state.last_error {
            report.reason = Some(format!(
                "{}; last error: {error}",
                report.reason.unwrap_or_default()
            ));
        }
        report
    }
}

// ---------------------------------------------------------------------------
// `profile: off` node
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn state_with(permission: PermissionLevel) -> LocationState {
        let mut state = LocationState::enabled(true, permission);
        state.profile = Some(Profile::Scripted);
        state
    }

    #[test]
    fn a_fix_round_trips_through_the_location_parcel_layout() {
        let mut fix = Fix::now("gps", 37.4220, -122.0841, 4.0);
        fix.altitude = Some(12.5);
        fix.speed = Some(3.5);
        fix.bearing = Some(90.0);
        fix.mock = true;
        let mut parcel = Parcel::new();
        write_location(&mut parcel, &fix).unwrap();
        parcel.set_data_position(0);
        assert_eq!(parcel.read_string8().unwrap().as_deref(), Some("gps"));
        let mask = parcel.read_int32().unwrap();
        assert_eq!(mask & mask::ACCURACY, mask::ACCURACY);
        assert_eq!(mask & mask::ALTITUDE, mask::ALTITUDE);
        assert_eq!(mask & mask::SPEED, mask::SPEED);
        assert_eq!(mask & mask::BEARING, mask::BEARING);
        assert_eq!(mask & mask::MOCK, mask::MOCK);
        assert_eq!(parcel.read_int64().unwrap(), fix.time_ms);
        assert_eq!(parcel.read_int64().unwrap(), fix.elapsed_realtime_ns);
        assert_eq!(parcel.read_double().unwrap(), 37.4220);
        assert_eq!(parcel.read_double().unwrap(), -122.0841);
        assert_eq!(parcel.read_double().unwrap(), 12.5);
        assert_eq!(parcel.read_float().unwrap(), 3.5);
        assert_eq!(parcel.read_float().unwrap(), 90.0);
        assert_eq!(parcel.read_float().unwrap(), 4.0);
        assert_eq!(parcel.read_int32().unwrap(), -1); // null extras
        assert!(
            parcel.read_int32().is_err(),
            "parcel must be fully consumed"
        );
    }

    #[test]
    fn a_coarse_caller_gets_a_gridded_fix_without_bearing_speed_or_altitude() {
        let mut fix = Fix::now("gps", 37.4223, -122.0842, 3.0);
        fix.altitude = Some(10.0);
        fix.speed = Some(2.0);
        fix.bearing = Some(45.0);
        let coarse = permit(&fix, PermissionLevel::Coarse);
        assert!(coarse.accuracy >= COARSE_MIN_ACCURACY_M);
        assert_eq!(coarse.altitude, None);
        assert_eq!(coarse.speed, None);
        assert_eq!(coarse.bearing, None);
        assert!(
            distance_m(
                fix.latitude,
                fix.longitude,
                coarse.latitude,
                coarse.longitude
            ) < 150.0
        );
        // Snapping is stable: the same fix twice lands on the same grid point.
        assert_eq!(
            coarse.latitude,
            permit(&fix, PermissionLevel::Coarse).latitude
        );
        // A fine caller sees the scripted point untouched.
        assert_eq!(permit(&fix, PermissionLevel::Fine), fix);
    }

    #[test]
    fn providers_follow_the_location_setting_except_passive() {
        let mut state = state_with(PermissionLevel::Fine);
        assert!(state.provider_enabled("gps"));
        state.location_enabled = false;
        assert!(!state.provider_enabled("gps"));
        assert!(!state.provider_enabled("network"));
        assert!(!state.provider_enabled("fused"));
        assert!(state.provider_enabled("passive"));
        assert!(!state.provider_enabled("nonesuch"));
        assert!(state.permitted_last("gps").is_none());
    }

    #[test]
    fn a_registered_listener_receives_each_fix_once_in_order() {
        let mut state = state_with(PermissionLevel::Fine);
        let listener = BinderId(0x1000_0001);
        state.registrations.push(Registration {
            sink: Sink::Listener(listener),
            provider: "gps".into(),
            package: "dev.acos.fixtures.locationprobe".into(),
            min_interval_ms: 0,
            interval_ms: 0,
            last_delivered: None,
        });
        let stamp = Stamp::new();
        let first = Fix::now("gps", 37.4220, -122.0841, 4.0);
        assert_eq!(
            deliver_to_registrations(&mut state, &stamp, first.clone()),
            1
        );
        let second = Fix::now("network", 37.4221, -122.0840, 20.0);
        assert_eq!(
            deliver_to_registrations(&mut state, &stamp, second),
            0,
            "a gps listener must not receive a network fix"
        );
        assert_eq!(state.pending.len(), 1);
        assert_eq!(state.delivered.len(), 1);
        assert_eq!(state.pending[0].code, listener_codes::ON_LOCATION_CHANGED);
        // The delivered parcel carries the fix.
        let mut parcel = state.pending[0].data.clone();
        parcel.set_data_position(0);
        parcel.enforce_interface(LISTENER_DESCRIPTOR).unwrap();
        assert_eq!(parcel.read_int32().unwrap(), 1); // list size
        assert_eq!(parcel.read_int32().unwrap(), 1); // present
        assert_eq!(parcel.read_string8().unwrap().as_deref(), Some("gps"));
    }

    #[test]
    fn a_fused_listener_mirrors_every_provider() {
        let mut state = state_with(PermissionLevel::Fine);
        state.registrations.push(Registration {
            sink: Sink::Listener(BinderId(0x1000_0002)),
            provider: "fused".into(),
            package: "dev.acos.fixtures.locationprobe".into(),
            min_interval_ms: 0,
            interval_ms: 0,
            last_delivered: None,
        });
        let stamp = Stamp::new();
        assert_eq!(
            deliver_to_registrations(&mut state, &stamp, Fix::now("network", 1.0, 2.0, 30.0)),
            1
        );
        assert_eq!(
            deliver_to_registrations(&mut state, &stamp, Fix::now("gps", 1.0, 2.0, 5.0)),
            1
        );
        assert_eq!(state.delivered_count, 2);
    }

    #[test]
    fn a_disabled_location_setting_delivers_nothing_and_keeps_the_last_fix() {
        let mut state = state_with(PermissionLevel::Fine);
        state.registrations.push(Registration {
            sink: Sink::Listener(BinderId(0x1000_0003)),
            provider: "gps".into(),
            package: "p".into(),
            min_interval_ms: 0,
            interval_ms: 0,
            last_delivered: None,
        });
        let stamp = Stamp::new();
        deliver_to_registrations(&mut state, &stamp, Fix::now("gps", 1.0, 2.0, 5.0));
        state.location_enabled = false;
        let delivered =
            deliver_to_registrations(&mut state, &stamp, Fix::now("gps", 3.0, 4.0, 5.0));
        assert_eq!(delivered, 0);
        assert!(state.permitted_last("gps").is_none());
    }

    #[test]
    fn the_no_geocoder_path_answers_none_and_a_scripted_one_answers_addresses() {
        assert!(reverse_geocode(None, 1.0, 2.0, 1).is_none());
        assert!(forward_geocode(None, "x", 1).is_none());
        let script = GeocoderScript {
            present: true,
            places: vec![ScriptedPlace {
                latitude: 37.4220,
                longitude: -122.0841,
                max_distance_m: 500.0,
                addresses: vec![AddressRecord {
                    lines: vec!["1600 Amphitheatre Parkway".into()],
                    locality: Some("Mountain View".into()),
                    ..AddressRecord::default()
                }],
            }],
            by_name: BTreeMap::new(),
            calls: Vec::new(),
        };
        let answers = reverse_geocode(Some(&script), 37.4221, -122.0840, 5).unwrap();
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0].locality.as_deref(), Some("Mountain View"));
        // Outside the radius: an empty list, not an error (the query succeeded).
        let answers = reverse_geocode(Some(&script), 0.0, 0.0, 5).unwrap();
        assert!(answers.is_empty());
        // `present: false` is the framework's no-geocoder path.
        let absent = GeocoderScript {
            present: false,
            ..script
        };
        assert!(reverse_geocode(Some(&absent), 37.4221, -122.0840, 5).is_none());
    }

    #[test]
    fn an_address_parcel_matches_the_framework_field_order() {
        let address = AddressRecord {
            language: "en".into(),
            country: "US".into(),
            lines: vec!["1 Infinite Loop".into(), "Cupertino".into()],
            feature_name: Some("Apple Park".into()),
            admin_area: Some("CA".into()),
            locality: Some("Cupertino".into()),
            country_code: Some("US".into()),
            country_name: Some("United States".into()),
            latitude: Some(37.3318),
            longitude: Some(-122.0312),
            ..AddressRecord::default()
        };
        let mut parcel = Parcel::new();
        write_address(&mut parcel, &address).unwrap();
        parcel.set_data_position(0);
        assert_eq!(parcel.read_string16().unwrap().as_deref(), Some("en"));
        assert_eq!(parcel.read_string16().unwrap().as_deref(), Some("US"));
        assert_eq!(parcel.read_int32().unwrap(), 2); // address lines
        assert_eq!(parcel.read_int32().unwrap(), 0);
        assert_eq!(
            parcel.read_string16().unwrap().as_deref(),
            Some("1 Infinite Loop")
        );
        assert_eq!(parcel.read_int32().unwrap(), 1);
        assert_eq!(
            parcel.read_string16().unwrap().as_deref(),
            Some("Cupertino")
        );
        assert_eq!(
            parcel.read_string16().unwrap().as_deref(),
            Some("Apple Park")
        );
        assert_eq!(parcel.read_string16().unwrap().as_deref(), Some("CA"));
        assert!(parcel.read_string16().unwrap().is_none()); // sub-admin area
        assert_eq!(
            parcel.read_string16().unwrap().as_deref(),
            Some("Cupertino")
        );
        assert!(parcel.read_string16().unwrap().is_none()); // sub-locality
        assert!(parcel.read_string16().unwrap().is_none()); // thoroughfare
        assert!(parcel.read_string16().unwrap().is_none()); // sub-thoroughfare
        assert!(parcel.read_string16().unwrap().is_none()); // premises
        assert!(parcel.read_string16().unwrap().is_none()); // postal code
        assert_eq!(parcel.read_string16().unwrap().as_deref(), Some("US"));
        assert_eq!(
            parcel.read_string16().unwrap().as_deref(),
            Some("United States")
        );
        assert_eq!(parcel.read_int32().unwrap(), 1);
        assert_eq!(parcel.read_double().unwrap(), 37.3318);
        assert_eq!(parcel.read_int32().unwrap(), 1);
        assert_eq!(parcel.read_double().unwrap(), -122.0312);
        assert!(parcel.read_string16().unwrap().is_none()); // phone
        assert!(parcel.read_string16().unwrap().is_none()); // url
        assert_eq!(parcel.read_int32().unwrap(), -1); // null extras
    }
}
