//! Windows default recording-device switching for the microphone session,
//! from `platform/windows/gui/runtime/session_microphone_defaults.cpp`.
//!
//! While a controller shares its microphone, the host makes VB-CABLE the
//! default capture endpoint for the console, multimedia and communications
//! roles. It snapshots the previous endpoints in `HKCU\Software\CaCrRemote`
//! and restores them when the session ends, keeping a microphone the user
//! picked during the session.

/// The three Windows default-endpoint roles.
pub const ROLE_CONSOLE: usize = 0;
pub const ROLE_MULTIMEDIA: usize = 1;
pub const ROLE_COMMUNICATIONS: usize = 2;

/// The Windows APIs the state machine needs; a fake implements it in tests.
pub trait DefaultDevices {
    /// The current default capture endpoint for each role.
    fn current(&mut self) -> Option<[String; 3]>;
    /// The id of the active VB-CABLE capture endpoint, if it is installed.
    fn cable_capture(&mut self) -> Option<String>;
    /// Makes `id` the default capture endpoint for `role`.
    fn set_default(&mut self, id: &str, role: usize) -> bool;
    /// The endpoints saved before the previous session, or four empty ids.
    fn load_snapshot(&mut self) -> [String; 4];
    /// Persists `snapshot`; returns false when it cannot be written.
    fn save_snapshot(&mut self, snapshot: &[String; 4]) -> bool;
    /// Removes the saved snapshot after a complete restore.
    fn delete_snapshot(&mut self);
}

/// Snapshot layout: the cable endpoint followed by the console, multimedia
/// and communications endpoints.
pub struct SessionMicrophoneDefaults<D> {
    devices: D,
    connected: bool,
    selected_roles: [bool; 3],
    snapshot: [String; 4],
}

impl<D: DefaultDevices> SessionMicrophoneDefaults<D> {
    pub fn with_devices(devices: D) -> Self {
        Self {
            devices,
            connected: false,
            selected_roles: [false; 3],
            snapshot: Default::default(),
        }
    }

    /// Restores a snapshot left by an interrupted session and adopts it.
    pub fn recover(&mut self) {
        self.snapshot = self.devices.load_snapshot();
        self.refresh();
    }

    /// Starts or ends the microphone session and applies the switch.
    pub fn set_connected(&mut self, connected: bool) {
        if self.connected == connected {
            return;
        }
        if connected && !self.snapshot[ROLE_CONSOLE].is_empty() {
            self.refresh();
        }
        self.connected = connected;
        self.selected_roles = [false; 3];
        self.refresh();
    }

    /// Switches every role to the cable, or restores the saved endpoints.
    pub fn refresh(&mut self) {
        if self.connected {
            if self.selected_roles.iter().all(|selected| *selected) {
                return;
            }
        } else if self.snapshot[0].is_empty() {
            return;
        }
        let Some(current) = self.devices.current() else {
            return;
        };

        if self.connected {
            let Some(cable) = self.devices.cable_capture() else {
                return;
            };
            if cable.is_empty() {
                return;
            }
            if self.snapshot[0].is_empty() {
                // Windows may already have moved all roles to the cable.
                if current.iter().all(|endpoint| endpoint == &cable) {
                    self.selected_roles = [true; 3];
                    return;
                }
                let before = [
                    cable.clone(),
                    current[ROLE_CONSOLE].clone(),
                    current[ROLE_MULTIMEDIA].clone(),
                    current[ROLE_COMMUNICATIONS].clone(),
                ];
                if !self.devices.save_snapshot(&before) {
                    return;
                }
                self.snapshot = before;
            }
            if cable != self.snapshot[0] {
                return;
            }
            for role in 0..3 {
                if self.selected_roles[role] {
                    continue;
                }
                self.selected_roles[role] =
                    current[role] == cable || self.devices.set_default(&cable, role);
            }
            return;
        }

        // Only restore roles still on the cable: a microphone the user picked
        // during the session stays selected.
        let mut restored = true;
        for role in 0..3 {
            let previous = &self.snapshot[1 + role];
            if current[role] == self.snapshot[0]
                && previous != &current[role]
                && !self.devices.set_default(previous, role)
            {
                restored = false;
            }
        }
        if restored {
            self.devices.delete_snapshot();
            self.snapshot = Default::default();
        }
    }
}

/// Encodes the registry `REG_MULTI_SZ` value: each id NUL-terminated, then a
/// final NUL.
pub fn encode_snapshot(snapshot: &[String; 4]) -> Vec<u16> {
    let mut data = Vec::new();
    for id in snapshot {
        data.extend(id.encode_utf16());
        data.push(0);
    }
    data.push(0);
    data
}

/// Parses a `REG_MULTI_SZ` value into the four endpoint ids. A truncated or
/// empty value is treated as no snapshot.
pub fn decode_snapshot(data: &[u16]) -> Option<[String; 4]> {
    let mut snapshot: [String; 4] = Default::default();
    let mut remaining = data;
    for slot in &mut snapshot {
        let end = remaining.iter().position(|unit| *unit == 0)?;
        if end == 0 {
            return None;
        }
        *slot = String::from_utf16(&remaining[..end]).ok()?;
        remaining = &remaining[end + 1..];
    }
    Some(snapshot)
}

#[cfg(not(target_os = "windows"))]
pub struct PlatformSessionMicrophoneDefaults;

#[cfg(not(target_os = "windows"))]
impl PlatformSessionMicrophoneDefaults {
    pub fn new() -> Self {
        Self
    }

    pub fn recover(&mut self) {}

    pub fn set_connected(&mut self, _connected: bool) {}
}

#[cfg(not(target_os = "windows"))]
impl Default for PlatformSessionMicrophoneDefaults {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct FakeDevices {
        current: [String; 3],
        cable: Option<String>,
        snapshot: [String; 4],
        saved: Vec<[String; 4]>,
        deleted: usize,
        fail_save: bool,
        fail_set: bool,
        selections: Vec<(String, usize)>,
    }

    impl FakeDevices {
        fn with(current: [&str; 3], cable: &str) -> Self {
            Self {
                current: current.map(str::to_string),
                cable: Some(cable.to_string()),
                ..Self::default()
            }
        }
    }

    impl DefaultDevices for FakeDevices {
        fn current(&mut self) -> Option<[String; 3]> {
            Some(self.current.clone())
        }

        fn cable_capture(&mut self) -> Option<String> {
            self.cable.clone()
        }

        fn set_default(&mut self, id: &str, role: usize) -> bool {
            if self.fail_set {
                return false;
            }
            self.current[role] = id.to_string();
            self.selections.push((id.to_string(), role));
            true
        }

        fn load_snapshot(&mut self) -> [String; 4] {
            self.snapshot.clone()
        }

        fn save_snapshot(&mut self, snapshot: &[String; 4]) -> bool {
            if self.fail_save {
                return false;
            }
            self.snapshot = snapshot.clone();
            self.saved.push(snapshot.clone());
            true
        }

        fn delete_snapshot(&mut self) {
            self.deleted += 1;
            self.snapshot = Default::default();
        }
    }

    #[test]
    fn switches_every_role_and_saves_the_original_endpoints() {
        let mut state = SessionMicrophoneDefaults::with_devices(FakeDevices::with(
            ["mic", "mic", "mic"],
            "cable",
        ));
        state.set_connected(true);
        assert_eq!(state.devices.current, ["cable", "cable", "cable"]);
        assert_eq!(state.devices.saved.len(), 1);
        assert_eq!(state.devices.saved[0][1..], ["mic", "mic", "mic"]);
    }

    #[test]
    fn keeps_an_endpoint_the_user_picked_during_the_session() {
        let mut state = SessionMicrophoneDefaults::with_devices(FakeDevices::with(
            ["mic", "mic", "mic"],
            "cable",
        ));
        state.set_connected(true);
        state.devices.current[1] = "headset".to_string();
        state.set_connected(false);
        assert_eq!(state.devices.current[0], "mic");
        assert_eq!(state.devices.current[1], "headset");
        assert_eq!(state.devices.current[2], "mic");
        assert_eq!(state.devices.deleted, 1);
    }

    #[test]
    fn does_not_switch_when_the_saved_cable_changed() {
        let mut state = SessionMicrophoneDefaults::with_devices(FakeDevices::with(
            ["mic", "mic", "mic"],
            "cable",
        ));
        state.set_connected(true);
        let selections = state.devices.selections.len();
        state.devices.cable = Some("other-cable".to_string());
        state.selected_roles = [false; 3];
        state.refresh();
        assert_eq!(state.devices.selections.len(), selections);
        assert_eq!(state.devices.current, ["cable", "cable", "cable"]);
    }

    #[test]
    fn skips_saving_when_all_roles_already_use_the_cable() {
        let mut state = SessionMicrophoneDefaults::with_devices(FakeDevices::with(
            ["cable", "cable", "cable"],
            "cable",
        ));
        state.set_connected(true);
        assert!(state.devices.saved.is_empty());
        assert_eq!(state.selected_roles, [true; 3]);
    }

    #[test]
    fn failed_snapshot_write_leaves_the_endpoints_alone() {
        let mut devices = FakeDevices::with(["mic", "mic", "mic"], "cable");
        devices.fail_save = true;
        let mut state = SessionMicrophoneDefaults::with_devices(devices);
        state.set_connected(true);
        assert!(state.devices.selections.is_empty());
        assert_eq!(state.devices.current, ["mic", "mic", "mic"]);
    }

    #[test]
    fn recover_restores_a_snapshot_left_by_an_interrupted_session() {
        let mut devices = FakeDevices::with(["cable", "headset", "cable"], "cable");
        devices.snapshot = [
            "cable".to_string(),
            "console".to_string(),
            "multimedia".to_string(),
            "communications".to_string(),
        ];
        let mut state = SessionMicrophoneDefaults::with_devices(devices);
        state.recover();
        assert_eq!(state.devices.current[0], "console");
        assert_eq!(state.devices.current[1], "headset");
        assert_eq!(state.devices.current[2], "communications");
        assert_eq!(state.devices.deleted, 1);
    }
}

#[cfg(target_os = "windows")]
pub use windows_impl::PlatformSessionMicrophoneDefaults;

#[cfg(target_os = "windows")]
mod windows_impl {
    use std::ffi::c_void;

    use windows::core::{IUnknown, Interface, GUID, HRESULT, PCWSTR};
    use windows::Win32::Foundation::{PROPERTYKEY, RPC_E_CHANGED_MODE, S_OK};
    use windows::Win32::Media::Audio::{
        eCapture, eCommunications, eConsole, eMultimedia, ERole, IMMDevice, IMMDeviceEnumerator,
        MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_APARTMENTTHREADED, STGM_READ,
    };
    use windows::Win32::System::Variant::VT_LPWSTR;
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
    use windows_sys::Win32::System::Registry::{
        RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_MULTI_SZ,
        RRF_RT_REG_MULTI_SZ,
    };

    use super::{decode_snapshot, encode_snapshot, DefaultDevices};
    use super::{
        SessionMicrophoneDefaults as State, ROLE_COMMUNICATIONS, ROLE_CONSOLE, ROLE_MULTIMEDIA,
    };

    const KEY: &str = "Software\\CaCrRemote";
    const VALUE: &str = "SessionMicrophoneDefaults";
    const SNAPSHOT_LIMIT: usize = 128 * 1024;
    const VB_CABLE: &str = "VB-Audio Virtual Cable";

    const PKEY_DEVICE_INTERFACE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0x026e516e_b814_414b_83cd_856d6fef4822),
        pid: 2,
    };
    const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
        pid: 14,
    };

    // The documented SDK has no default-endpoint setter; Windows exposes it
    // through this policy COM interface, as the C++ original did.
    const POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
    const POLICY_CONFIG_IID: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);

    #[repr(C)]
    struct PolicyConfigVtbl {
        query_interface: unsafe extern "system" fn(),
        add_ref: unsafe extern "system" fn(),
        release: unsafe extern "system" fn(),
        get_mix_format: unsafe extern "system" fn(),
        get_device_format: unsafe extern "system" fn(),
        reset_device_format: unsafe extern "system" fn(),
        set_device_format: unsafe extern "system" fn(),
        get_processing_period: unsafe extern "system" fn(),
        set_processing_period: unsafe extern "system" fn(),
        get_share_mode: unsafe extern "system" fn(),
        set_share_mode: unsafe extern "system" fn(),
        get_property_value: unsafe extern "system" fn(),
        set_property_value: unsafe extern "system" fn(),
        set_default_endpoint: unsafe extern "system" fn(*mut c_void, PCWSTR, ERole) -> HRESULT,
    }

    /// Balances `CoInitializeEx` only when this call initialized the apartment.
    struct Apartment {
        initialized: bool,
    }

    impl Apartment {
        fn new() -> Self {
            // SAFETY: no pointers are passed; COM is process-wide.
            let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            if result == RPC_E_CHANGED_MODE {
                return Self { initialized: false };
            }
            Self {
                initialized: result == S_OK,
            }
        }
    }

    impl Drop for Apartment {
        fn drop(&mut self) {
            if self.initialized {
                // SAFETY: this thread initialized COM in this apartment.
                unsafe { CoUninitialize() };
            }
        }
    }

    #[derive(Default)]
    pub struct WindowsDefaultDevices;

    impl WindowsDefaultDevices {
        fn devices(&self) -> Option<IMMDeviceEnumerator> {
            // SAFETY: COM is initialized by the caller's `Apartment`; the
            // class and interface ids are the documented MMDevice ones.
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None::<&IUnknown>, CLSCTX_ALL).ok() }
        }
    }

    fn device_id(device: &IMMDevice) -> Option<String> {
        // SAFETY: `GetId` returns a task-allocated NUL-terminated string that
        // is copied before it is freed.
        unsafe {
            let id = device.GetId().ok()?;
            let value = id.to_string().ok();
            CoTaskMemFree(Some(id.0.cast()));
            value
        }
    }

    fn property_string(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
        // SAFETY: `GetValue` fills a PROPVARIANT owned by the caller; only the
        // string arm is read and the value is cleared afterwards.
        unsafe {
            let mut value: PROPVARIANT = store.GetValue(key).ok()?;
            let inner = &*value.Anonymous.Anonymous;
            let text = if inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null() {
                inner.Anonymous.pwszVal.to_string().ok()
            } else {
                None
            };
            let _ = PropVariantClear(&mut value);
            text
        }
    }

    fn cable_capture(devices: &IMMDeviceEnumerator) -> Option<String> {
        // SAFETY: the collection and its items are COM objects kept alive by
        // their smart pointers; `STGM_READ` opens the property store read-only.
        unsafe {
            let collection = devices
                .EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)
                .ok()?;
            for index in 0..collection.GetCount().ok()? {
                let Ok(device) = collection.Item(index) else {
                    continue;
                };
                let Ok(store) = device.OpenPropertyStore(STGM_READ) else {
                    continue;
                };
                let cable = property_string(&store, &PKEY_DEVICE_INTERFACE_FRIENDLY_NAME)
                    .as_deref()
                    == Some(VB_CABLE)
                    || property_string(&store, &PKEY_DEVICE_FRIENDLY_NAME)
                        .is_some_and(|name| name.ends_with(&format!(" ({VB_CABLE})")));
                if cable {
                    return device_id(&device);
                }
            }
        }
        None
    }

    fn set_default_endpoint(id: &str, role: ERole) -> bool {
        let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: the policy object is a COM object created here; its vtable
        // follows the interface declaration above and the string is NUL
        // terminated for the duration of the call.
        unsafe {
            let unknown: IUnknown =
                match CoCreateInstance(&POLICY_CONFIG_CLIENT, None::<&IUnknown>, CLSCTX_ALL) {
                    Ok(unknown) => unknown,
                    Err(_) => return false,
                };
            let mut policy: *mut c_void = std::ptr::null_mut();
            if unknown.query(&POLICY_CONFIG_IID, &mut policy).is_err() || policy.is_null() {
                return false;
            }
            let vtable = *(policy as *const *const PolicyConfigVtbl);
            ((*vtable).set_default_endpoint)(policy, PCWSTR(wide.as_ptr()), role).is_ok()
        }
    }

    impl DefaultDevices for WindowsDefaultDevices {
        fn current(&mut self) -> Option<[String; 3]> {
            let _apartment = Apartment::new();
            let devices = self.devices()?;
            let mut ids: [String; 3] = Default::default();
            let roles = [eConsole, eMultimedia, eCommunications];
            for (slot, role) in ids.iter_mut().zip(roles) {
                // SAFETY: the enumerator returns a live device for the role.
                let device = unsafe { devices.GetDefaultAudioEndpoint(eCapture, role).ok()? };
                *slot = device_id(&device)?;
            }
            Some(ids)
        }

        fn cable_capture(&mut self) -> Option<String> {
            let _apartment = Apartment::new();
            let devices = self.devices()?;
            cable_capture(&devices)
        }

        fn set_default(&mut self, id: &str, role: usize) -> bool {
            let _apartment = Apartment::new();
            let role = match role {
                ROLE_CONSOLE => eConsole,
                ROLE_MULTIMEDIA => eMultimedia,
                ROLE_COMMUNICATIONS => eCommunications,
                _ => return false,
            };
            set_default_endpoint(id, role)
        }

        fn load_snapshot(&mut self) -> [String; 4] {
            let key = wide(KEY);
            let value = wide(VALUE);
            let mut size = 0u32;
            // SAFETY: a null buffer asks for the required byte size.
            let result = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    value.as_ptr(),
                    RRF_RT_REG_MULTI_SZ,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut size,
                )
            };
            if result != 0 || size < 2 || size as usize > SNAPSHOT_LIMIT {
                return Default::default();
            }
            let mut data = vec![0u16; size as usize / 2 + 1];
            // SAFETY: the buffer is at least as large as the size reported.
            let result = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    value.as_ptr(),
                    RRF_RT_REG_MULTI_SZ,
                    std::ptr::null_mut(),
                    data.as_mut_ptr().cast(),
                    &mut size,
                )
            };
            if result != 0 {
                return Default::default();
            }
            data.truncate(size as usize / 2);
            decode_snapshot(&data).unwrap_or_default()
        }

        fn save_snapshot(&mut self, snapshot: &[String; 4]) -> bool {
            let key = wide(KEY);
            let value = wide(VALUE);
            let data = encode_snapshot(snapshot);
            // SAFETY: `data` is a live multi-string buffer for the call.
            unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    value.as_ptr(),
                    REG_MULTI_SZ,
                    data.as_ptr().cast(),
                    (data.len() * 2) as u32,
                ) == 0
            }
        }

        fn delete_snapshot(&mut self) {
            let key = wide(KEY);
            let value = wide(VALUE);
            // SAFETY: both strings are NUL terminated for the call.
            unsafe {
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr());
            }
        }
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub type PlatformSessionMicrophoneDefaults = State<WindowsDefaultDevices>;

    impl State<WindowsDefaultDevices> {
        pub fn new() -> Self {
            Self::with_devices(WindowsDefaultDevices)
        }
    }

    impl Default for State<WindowsDefaultDevices> {
        fn default() -> Self {
            Self::new()
        }
    }

    #[cfg(test)]
    mod tests {
        use super::super::{decode_snapshot, encode_snapshot};

        #[test]
        fn snapshot_round_trips_the_multi_string() {
            let snapshot = [
                "cable".to_string(),
                "console".to_string(),
                "multimedia".to_string(),
                "communications".to_string(),
            ];
            let data = encode_snapshot(&snapshot);
            assert_eq!(data.last(), Some(&0));
            assert_eq!(decode_snapshot(&data), Some(snapshot));
        }

        #[test]
        fn snapshot_rejects_empty_and_truncated_values() {
            assert_eq!(decode_snapshot(&[0, 0]), None);
            assert_eq!(decode_snapshot(&[b'c' as u16, 0, 0, 0]), None);
        }
    }
}
