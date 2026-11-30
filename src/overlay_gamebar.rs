//! Xbox Game Bar presentation backend implementing `OverlayBackend`.
//! Publishes premultiplied BGRA surfaces into AppContainer-accessible Win32 shared memory
//! and signals a named auto-reset event (`SetEvent`) only when the crosshair changes (0% CPU idle).

use crate::backend::{BgraSurface, OverlayBackend};
use crate::win32_raii::OwnedHandle;
use std::mem::size_of;
use std::ptr::copy_nonoverlapping;
use std::sync::atomic::{fence, Ordering};
use windows::core::{s, w, PCWSTR};
use windows::Win32::Foundation::{
    E_ACCESSDENIED, LocalFree, HLOCAL, INVALID_HANDLE_VALUE,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS,
    PAGE_READWRITE,
};
use windows::Win32::System::Threading::{
    CreateEventW, OpenEventW, SetEvent, SYNCHRONIZATION_ACCESS_RIGHTS,
};

pub const GAMEBAR_MAGIC: u32 = 0x5A43_4742;
pub const GAMEBAR_VERSION: u32 = 1;
pub const MAX_SHARED_SIDE: usize = 512;
pub const MAX_SHARED_PIXEL_BYTES: usize = MAX_SHARED_SIDE * MAX_SHARED_SIDE * 4;
const SURFACE_LEAF_NAME: &str = "ZeroCrosshair_GameBar_Surface_v1";
const UPDATE_LEAF_NAME: &str = "ZeroCrosshair_GameBar_Update_v1";
const ALIVE_LEAF_NAME: &str = "ZeroCrosshair_GameBar_Alive_v1";
pub(crate) const FPS_SURFACE_LEAF_NAME: &str = "ZeroCrosshair_GameBar_Fps_Surface_v1";
pub(crate) const FPS_UPDATE_LEAF_NAME: &str = "ZeroCrosshair_GameBar_Fps_Update_v1";
pub(crate) const FPS_ALIVE_LEAF_NAME: &str = "ZeroCrosshair_GameBar_Fps_Alive_v1";
const DEFAULT_WIDGET_PFN: &str = "ZeroCrosshair.TacticalOptics_h493bktj1y4zw";
pub const SHARED_ALIVE_EVENT_NAME: PCWSTR = w!("Local\\ZeroCrosshair_GameBar_Alive_v1");

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Minimal zero-dependency FIPS 180-4 SHA-256 used to derive the canonical Windows AppContainer SID
/// (`S-1-15-2-<7 little-endian u32s of SHA-256(UTF-16LE(lowercase(PFN)))>`).
/// Works identically in both packaged MSIX (`runFullTrust`) and unpackaged processes without
/// tripping Windows' `DeriveAppContainerSidFromAppContainerName` / `ERROR_NOT_APPCONTAINER` quirks.
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn derive_appcontainer_sid_string(pfn: &str) -> String {
    let lower = pfn.to_ascii_lowercase();
    let mut utf16_le = Vec::with_capacity(lower.len() * 2);
    for u in lower.encode_utf16() {
        utf16_le.extend_from_slice(&u.to_le_bytes());
    }
    let digest = sha256(&utf16_le);
    let sub = |idx: usize| -> u32 {
        u32::from_le_bytes([
            digest[idx * 4],
            digest[idx * 4 + 1],
            digest[idx * 4 + 2],
            digest[idx * 4 + 3],
        ])
    };
    format!(
        "S-1-15-2-{}-{}-{}-{}-{}-{}-{}",
        sub(0),
        sub(1),
        sub(2),
        sub(3),
        sub(4),
        sub(5),
        sub(6),
    )
}

fn current_package_family_name() -> Option<String> {
    type GetCurrentPfnFn = unsafe extern "system" fn(*mut u32, *mut u16) -> i32;
    let kernel32 = unsafe { GetModuleHandleW(w!("kernel32.dll")) }.ok()?;
    let proc = unsafe { GetProcAddress(kernel32, s!("GetCurrentPackageFamilyName")) }?;
    let func: GetCurrentPfnFn = unsafe { std::mem::transmute(proc) };

    let mut len: u32 = 0;
    let res = unsafe { func(&mut len, std::ptr::null_mut()) };
    // ERROR_INSUFFICIENT_BUFFER (122)
    if res != 122 || len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    if unsafe { func(&mut len, buf.as_mut_ptr()) } != 0 || len == 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let name = String::from_utf16_lossy(&buf[..end]);
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

/// Resolves the widget AppContainer's kernel object namespace (`AppContainerNamedObjects\<SID>`)
/// and its string SID deterministically so both packaged MSIX `runFullTrust` and unpackaged
/// processes always share the exact same named section and events with the UWP widget.
fn resolve_widget_appcontainer_namespace() -> Option<(String, String)> {
    let pfn = current_package_family_name().unwrap_or_else(|| DEFAULT_WIDGET_PFN.to_string());
    let sid_str = derive_appcontainer_sid_string(&pfn);
    let ac_path = format!("AppContainerNamedObjects\\{sid_str}");
    Some((ac_path, sid_str))
}

/// Fixed shared-memory header read by the companion UWP/C++-WinRT Xbox Game Bar widget.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SharedSurfaceHeader {
    pub magic: u32,
    pub version: u32,
    pub seq: u32,
    pub visible: u32,
    pub width: u32,
    pub height: u32,
    pub offset_x: i32,
    pub offset_y: i32,
    pub pixel_bytes: u32,
}

const HEADER_BYTES: usize = size_of::<SharedSurfaceHeader>();
const MAPPING_BYTES: usize = HEADER_BYTES + MAX_SHARED_PIXEL_BYTES;

struct OwnedLocalSd(PSECURITY_DESCRIPTOR);

impl Drop for OwnedLocalSd {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0 .0)));
            }
        }
    }
}

fn build_sddl_sa(sddl: PCWSTR) -> Option<(OwnedLocalSd, SECURITY_ATTRIBUTES)> {
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl, SDDL_REVISION_1, &mut sd, None)
            .ok()?;
    }
    let guard = OwnedLocalSd(sd);
    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: guard.0 .0,
        bInheritHandle: false.into(),
    };
    Some((guard, sa))
}

struct MappedView(MEMORY_MAPPED_VIEW_ADDRESS);

impl Drop for MappedView {
    fn drop(&mut self) {
        if !self.0.Value.is_null() {
            unsafe {
                let _ = UnmapViewOfFile(self.0);
            }
        }
    }
}

/// Publishes `BgraSurface` frames into Win32 shared memory for `zero_crosshair_widget.exe`.
pub struct GameBarBackend {
    // Declare view BEFORE mapping handle so UnmapViewOfFile runs before CloseHandle.
    view: MappedView,
    _mapping: OwnedHandle,
    update_event: OwnedHandle,
    seq: u32,
    visible: bool,
    width: u32,
    height: u32,
    offset_x: i32,
    offset_y: i32,
    pixel_bytes: u32,
}

impl GameBarBackend {
    /// Creates the AppContainer-accessible shared memory section and update event inside
    /// the widget's AppContainer named-object directory (falling back to `Local\` if unavailable).
    pub fn create() -> Result<Self, String> {
        Self::create_for_leaves(SURFACE_LEAF_NAME, UPDATE_LEAF_NAME)
    }

    /// Creates a Game Bar shared-memory channel for any pair of surface/update leaf names
    /// (used both for the central reticle widget and the companion FPS HUD widget).
    pub(crate) fn create_for_leaves(
        surface_leaf: &str,
        update_leaf: &str,
    ) -> Result<Self, String> {
        if let Some((ac_path, sid_str)) = resolve_widget_appcontainer_namespace() {
            let map_sddl = if sid_str.is_empty() {
                "D:(A;;GA;;;OW)(A;;GR;;;AC)".to_string()
            } else {
                format!("D:(A;;GA;;;OW)(A;;GR;;;{sid_str})(A;;GR;;;AC)")
            };
            let ev_sddl = if sid_str.is_empty() {
                "D:(A;;GA;;;OW)(A;;0x00100000;;;AC)".to_string()
            } else {
                format!("D:(A;;GA;;;OW)(A;;0x00100000;;;{sid_str})(A;;0x00100000;;;AC)")
            };
            for prefix in [format!("Local\\{ac_path}"), ac_path] {
                let map_name = to_wide_null(&format!("{prefix}\\{surface_leaf}"));
                let ev_name = to_wide_null(&format!("{prefix}\\{update_leaf}"));
                if let Ok(backend) = Self::create_with_names_and_sddl(
                    PCWSTR(map_name.as_ptr()),
                    PCWSTR(ev_name.as_ptr()),
                    &map_sddl,
                    &ev_sddl,
                ) {
                    return Ok(backend);
                }
            }
        }
        let fallback_map = to_wide_null(&format!("Local\\{surface_leaf}"));
        let fallback_ev = to_wide_null(&format!("Local\\{update_leaf}"));
        Self::create_with_names_and_sddl(
            PCWSTR(fallback_map.as_ptr()),
            PCWSTR(fallback_ev.as_ptr()),
            "D:(A;;GA;;;OW)(A;;GR;;;AC)",
            "D:(A;;GA;;;OW)(A;;0x00100000;;;AC)",
        )
    }

    #[cfg(test)]
    fn create_with_names(mapping_name: PCWSTR, event_name: PCWSTR) -> Result<Self, String> {
        Self::create_with_names_and_sddl(
            mapping_name,
            event_name,
            "D:(A;;GA;;;OW)(A;;GR;;;AC)",
            "D:(A;;GA;;;OW)(A;;0x00100000;;;AC)",
        )
    }

    fn create_with_names_and_sddl(
        mapping_name: PCWSTR,
        event_name: PCWSTR,
        map_sddl: &str,
        ev_sddl: &str,
    ) -> Result<Self, String> {
        let map_sddl_w = to_wide_null(map_sddl);
        let map_sa = build_sddl_sa(PCWSTR(map_sddl_w.as_ptr()));
        let map_sa_ptr = map_sa.as_ref().map(|(_, sa)| sa as *const SECURITY_ATTRIBUTES);

        let mapping_handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                map_sa_ptr,
                PAGE_READWRITE,
                0,
                MAPPING_BYTES as u32,
                mapping_name,
            )
        }
        .map_err(|e| format!("CreateFileMappingW(GameBar) failed: {e}"))?;
        let mapping = OwnedHandle(mapping_handle);

        let view_addr = unsafe { MapViewOfFile(mapping.0, FILE_MAP_WRITE, 0, 0, MAPPING_BYTES) };
        if view_addr.Value.is_null() {
            return Err("MapViewOfFile(GameBar) returned null pointer".to_string());
        }
        let view = MappedView(view_addr);

        let ev_sddl_w = to_wide_null(ev_sddl);
        let ev_sa = build_sddl_sa(PCWSTR(ev_sddl_w.as_ptr()));
        let ev_sa_ptr = ev_sa.as_ref().map(|(_, sa)| sa as *const SECURITY_ATTRIBUTES);

        let ev_handle = unsafe { CreateEventW(ev_sa_ptr, false, false, event_name) }
            .map_err(|e| format!("CreateEventW(GameBar) failed: {e}"))?;
        let update_event = OwnedHandle(ev_handle);

        // Preserve monotonic sequence counter if the widget still holds an existing mapping.
        let prev_hdr =
            unsafe { std::ptr::read_volatile(view.0.Value.cast::<SharedSurfaceHeader>()) };
        let initial_seq =
            if prev_hdr.magic == GAMEBAR_MAGIC && prev_hdr.version == GAMEBAR_VERSION {
                prev_hdr.seq
            } else {
                0
            };

        let mut backend = Self {
            view,
            _mapping: mapping,
            update_event,
            seq: initial_seq,
            visible: false,
            width: 64,
            height: 64,
            offset_x: 0,
            offset_y: 0,
            pixel_bytes: 0,
        };
        backend.publish_header_only();
        Ok(backend)
    }

    fn probe_event_exists(name: PCWSTR) -> bool {
        match unsafe { OpenEventW(SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0000), false, name) } {
            Ok(handle) => {
                let _guard = OwnedHandle(handle);
                true
            }
            Err(err) => {
                // Inside an AppContainer, CreateEventW(nullptr, ...) grants access only to the
                // AppContainer SID + SYSTEM, so a Medium-IL OpenEventW receives E_ACCESSDENIED
                // ONLY when the event object actually exists (a closed widget returns NOT_FOUND).
                err.code() == E_ACCESSDENIED
            }
        }
    }

    /// Probes whether the unified Xbox Game Bar HUD widget is currently open/active.
    pub fn is_widget_alive() -> bool {
        Self::probe_leaf_alive(ALIVE_LEAF_NAME, SHARED_ALIVE_EVENT_NAME)
    }

    /// Probes whether the Xbox Game Bar HUD widget capable of rendering FPS is currently open/active.
    /// The unified `ZeroCrosshair HUD` widget renders both reticle and 6-position FPS.
    pub fn is_fps_widget_alive() -> bool {
        Self::is_widget_alive()
            || Self::probe_leaf_alive(
                FPS_ALIVE_LEAF_NAME,
                w!("Local\\ZeroCrosshair_GameBar_Fps_Alive_v1"),
            )
    }

    /// Wakes the widget worker thread without modifying surface pixels (used when enabling FPS
    /// so the unified widget immediately attaches to the newly opened FPS shared-memory channel).
    pub fn pulse(&mut self) {
        self.write_header();
    }

    fn probe_leaf_alive(leaf: &str, fallback_local: PCWSTR) -> bool {
        if let Some((ac_path, _)) = resolve_widget_appcontainer_namespace() {
            for candidate in [
                format!("Local\\{ac_path}\\{leaf}"),
                format!("{ac_path}\\{leaf}"),
            ] {
                let wide = to_wide_null(&candidate);
                if Self::probe_event_exists(PCWSTR(wide.as_ptr())) {
                    return true;
                }
            }
        }
        Self::probe_event_exists(fallback_local)
    }

    fn write_header(&mut self) {
        self.seq = self.seq.wrapping_add(1);
        let header = SharedSurfaceHeader {
            magic: GAMEBAR_MAGIC,
            version: GAMEBAR_VERSION,
            seq: self.seq,
            visible: u32::from(self.visible),
            width: self.width,
            height: self.height,
            offset_x: self.offset_x,
            offset_y: self.offset_y,
            pixel_bytes: self.pixel_bytes,
        };
        fence(Ordering::Release);
        unsafe {
            std::ptr::write_volatile(self.view.0.Value.cast::<SharedSurfaceHeader>(), header);
        }
        fence(Ordering::SeqCst);
        unsafe {
            let _ = SetEvent(self.update_event.0);
        }
    }

    fn publish_header_only(&mut self) {
        self.write_header();
    }
}

impl Drop for GameBarBackend {
    fn drop(&mut self) {
        if self.visible {
            self.visible = false;
            self.write_header();
        }
    }
}

impl OverlayBackend for GameBarBackend {
    fn apply_surface(&mut self, surface: &BgraSurface, _x: i32, _y: i32) -> Result<(), String> {
        let expected = (surface.width as usize)
            .saturating_mul(surface.height as usize)
            .saturating_mul(4);
        if surface.pixels.len() != expected {
            return Err(format!(
                "GameBar surface mismatch: got {} bytes, expected {}",
                surface.pixels.len(),
                expected
            ));
        }
        if expected > MAX_SHARED_PIXEL_BYTES {
            return Err(format!(
                "GameBar surface exceeds max 512x512 limit ({expected} bytes)"
            ));
        }

        unsafe {
            let dst = self.view.0.Value.cast::<u8>().add(HEADER_BYTES);
            copy_nonoverlapping(surface.pixels.as_ptr(), dst, expected);
        }

        self.width = surface.width;
        self.height = surface.height;
        self.pixel_bytes = expected as u32;
        self.write_header();
        Ok(())
    }

    fn set_position(&mut self, _x: i32, _y: i32, _width: i32, _height: i32) -> Result<(), String> {
        // Trigger a header pulse so the UWP Game Bar widget re-centers on 4:3 / resolution switches.
        self.write_header();
        Ok(())
    }

    fn set_offsets(&mut self, offset_x: i32, offset_y: i32) {
        if self.offset_x != offset_x || self.offset_y != offset_y {
            self.offset_x = offset_x;
            self.offset_y = offset_y;
            self.write_header();
        }
    }

    fn set_visible(&mut self, visible: bool) {
        if self.visible != visible {
            self.visible = visible;
            self.write_header();
        }
    }

    fn is_visible(&self) -> bool {
        self.visible
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Memory::{OpenFileMappingW, FILE_MAP_READ};

    #[test]
    fn shared_memory_publishes_header_offsets_visibility_and_pixels() {
        let map_name = w!("Local\\ZeroCrosshair_Test_GameBar_Map");
        let ev_name = w!("Local\\ZeroCrosshair_Test_GameBar_Ev");

        let mut backend =
            GameBarBackend::create_with_names(map_name, ev_name).expect("create GameBarBackend");
        let mut surf = BgraSurface::new(4, 4);
        surf.pixels[0] = 0x88;
        surf.pixels[1] = 0xFF;
        surf.pixels[2] = 0x2B;
        surf.pixels[3] = 0xFF;

        backend.set_offsets(3, -2);
        backend.apply_surface(&surf, 0, 0).expect("apply_surface");
        backend.set_visible(true);
        assert!(backend.is_visible());

        let ro_handle =
            OwnedHandle(unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, map_name) }.unwrap());
        let ro_view =
            MappedView(unsafe { MapViewOfFile(ro_handle.0, FILE_MAP_READ, 0, 0, MAPPING_BYTES) });
        assert!(!ro_view.0.Value.is_null());

        let hdr = unsafe { std::ptr::read_volatile(ro_view.0.Value.cast::<SharedSurfaceHeader>()) };
        assert_eq!(hdr.magic, GAMEBAR_MAGIC);
        assert_eq!(hdr.version, GAMEBAR_VERSION);
        assert_eq!(hdr.visible, 1);
        assert_eq!(hdr.width, 4);
        assert_eq!(hdr.height, 4);
        assert_eq!(hdr.offset_x, 3);
        assert_eq!(hdr.offset_y, -2);
        assert_eq!(hdr.pixel_bytes, 64);

        let first_px = unsafe {
            std::slice::from_raw_parts(ro_view.0.Value.cast::<u8>().add(HEADER_BYTES), 4)
        };
        assert_eq!(first_px, &[0x88, 0xFF, 0x2B, 0xFF]);
    }

    #[test]
    fn widget_alive_probe_reflects_alive_event_presence() {
        let test_ev_name = w!("Local\\ZeroCrosshair_Test_Alive_v1");
        assert!(!GameBarBackend::probe_event_exists(test_ev_name));
        let ev = OwnedHandle(unsafe { CreateEventW(None, true, true, test_ev_name) }.unwrap());
        assert!(GameBarBackend::probe_event_exists(test_ev_name));
        drop(ev);
        assert!(!GameBarBackend::probe_event_exists(test_ev_name));
    }

    #[test]
    fn appcontainer_namespace_resolves_and_drop_hides_with_monotonic_seq() {
        assert_eq!(
            derive_appcontainer_sid_string(DEFAULT_WIDGET_PFN),
            "S-1-15-2-1728491218-3730049425-1578084660-104226562-1736817582-801464868-977124155"
        );
        let (ac_path, sid_str) =
            resolve_widget_appcontainer_namespace().expect("AppContainer namespace resolves");
        assert!(ac_path.starts_with("AppContainerNamedObjects\\S-1-15-2-"));
        assert!(sid_str.starts_with("S-1-15-2-"));

        let map_name = w!("Local\\ZeroCrosshair_Test_GameBar_Reopen_Map");
        let ev_name = w!("Local\\ZeroCrosshair_Test_GameBar_Reopen_Ev");

        // Keep an external reader handle open (simulating the UWP widget staying open across restarts).
        let mut backend1 =
            GameBarBackend::create_with_names(map_name, ev_name).expect("create backend1");
        let ro_handle =
            OwnedHandle(unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, map_name) }.unwrap());
        let ro_view =
            MappedView(unsafe { MapViewOfFile(ro_handle.0, FILE_MAP_READ, 0, 0, MAPPING_BYTES) });
        assert!(!ro_view.0.Value.is_null());

        backend1.set_visible(true);
        let hdr_visible =
            unsafe { std::ptr::read_volatile(ro_view.0.Value.cast::<SharedSurfaceHeader>()) };
        assert_eq!(hdr_visible.visible, 1);

        drop(backend1);
        let hdr_dropped =
            unsafe { std::ptr::read_volatile(ro_view.0.Value.cast::<SharedSurfaceHeader>()) };
        assert_eq!(hdr_dropped.visible, 0);
        assert!(hdr_dropped.seq > hdr_visible.seq);

        let backend2 =
            GameBarBackend::create_with_names(map_name, ev_name).expect("reopen backend2");
        let hdr_reopened =
            unsafe { std::ptr::read_volatile(ro_view.0.Value.cast::<SharedSurfaceHeader>()) };
        assert!(hdr_reopened.seq > hdr_dropped.seq);
        drop(backend2);
    }
}
