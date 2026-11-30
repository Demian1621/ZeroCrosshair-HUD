//! Zero-dependency compact tactical Share-Code encoder/decoder.
//! Encodes `XH3-<32 Base64URL chars>` with all extended parameters, anisotropic `scale_x`/`scale_y`,
//! and CRC-8 validation, while preserving backwards compatibility with `XH2-` and legacy `XH1-`.

use crate::profiles::{CrosshairProfile, CrosshairShape};
use std::fmt;

const PREFIX_V3: &str = "XH3-";
const VERSION_V1: u8 = 0x01;
const VERSION_V2: u8 = 0x02;
const VERSION_V3: u8 = 0x03;
const B64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareCodeError {
    PngNotSupported,
    InvalidPrefix,
    UnsupportedVersion(u8),
    InvalidFormat,
    InvalidChecksum,
    OutOfRange(&'static str),
}

impl ShareCodeError {
    /// Short tactical HUD status message.
    pub fn short_message(&self) -> &'static str {
        match self {
            Self::PngNotSupported => "SOLO VECTORIAL (PNG NO SOPORTADO)",
            Self::InvalidPrefix => "PREFIJO INVÁLIDO (USA XH3-/XH2-/XH1-)",
            Self::UnsupportedVersion(_) => "VERSIÓN NO SOPORTADA",
            Self::InvalidFormat => "FORMATO DE CÓDIGO INVÁLIDO",
            Self::InvalidChecksum => "CHECKSUM INVÁLIDO",
            Self::OutOfRange(_) => "PARÁMETROS FUERA DE RANGO",
        }
    }
}

impl fmt::Display for ShareCodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PngNotSupported => {
                write!(f, "Los códigos aplican solo a miras vectoriales (PNG no soportado)")
            }
            Self::InvalidPrefix => {
                write!(f, "Prefijo inválido: el código debe iniciar con XH3-, XH2- o XH1-")
            }
            Self::UnsupportedVersion(v) => write!(f, "Versión de código no soportada: XH{v}-"),
            Self::InvalidFormat => write!(f, "Formato Base64URL inválido o longitud incorrecta"),
            Self::InvalidChecksum => write!(f, "Checksum inválido: el código está dañado"),
            Self::OutOfRange(field) => write!(f, "Valor fuera de rango en campo: {field}"),
        }
    }
}

impl std::error::Error for ShareCodeError {}

fn crc8(data: &[u8]) -> u8 {
    let mut crc: u8 = 0x5A;
    for &byte in data {
        crc ^= byte;
        for _ in 0..8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ 0x07;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn encode_b64url(bytes: &[u8]) -> String {
    let mut out = String::with_capacity((bytes.len() * 4) / 3);
    for chunk in bytes.as_chunks::<3>().0 {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(B64_ALPHABET[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64_ALPHABET[((n >> 12) & 0x3F) as usize] as char);
        out.push(B64_ALPHABET[((n >> 6) & 0x3F) as usize] as char);
        out.push(B64_ALPHABET[(n & 0x3F) as usize] as char);
    }
    out
}

fn decode_b64url_char(c: u8) -> Option<u32> {
    match c {
        b'A'..=b'Z' => Some((c - b'A') as u32),
        b'a'..=b'z' => Some((c - b'a' + 26) as u32),
        b'0'..=b'9' => Some((c - b'0' + 52) as u32),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

fn decode_b64url_exact(encoded: &str, expected_bytes: usize) -> Result<Vec<u8>, ShareCodeError> {
    let raw = encoded.as_bytes();
    let expected_chars = (expected_bytes * 4) / 3;
    if raw.len() != expected_chars {
        return Err(ShareCodeError::InvalidFormat);
    }
    let mut out = vec![0u8; expected_bytes];
    for (i, chunk) in raw.as_chunks::<4>().0.iter().enumerate() {
        let c0 = decode_b64url_char(chunk[0]).ok_or(ShareCodeError::InvalidFormat)?;
        let c1 = decode_b64url_char(chunk[1]).ok_or(ShareCodeError::InvalidFormat)?;
        let c2 = decode_b64url_char(chunk[2]).ok_or(ShareCodeError::InvalidFormat)?;
        let c3 = decode_b64url_char(chunk[3]).ok_or(ShareCodeError::InvalidFormat)?;
        let n = (c0 << 18) | (c1 << 12) | (c2 << 6) | c3;
        out[i * 3] = ((n >> 16) & 0xFF) as u8;
        out[i * 3 + 1] = ((n >> 8) & 0xFF) as u8;
        out[i * 3 + 2] = (n & 0xFF) as u8;
    }
    Ok(out)
}

/// Encodes any vector `CrosshairProfile` into an `XH3-...` share code (32 Base64URL chars).
/// Returns `Err(ShareCodeError::PngNotSupported)` if the active shape is `Png`.
pub fn encode_profile(profile: &CrosshairProfile) -> Result<String, ShareCodeError> {
    let shape_bits: u8 = match profile.shape {
        CrosshairShape::Cross => 0,
        CrosshairShape::XCross => 1,
        CrosshairShape::TShape => 2,
        CrosshairShape::Chevron => 3,
        CrosshairShape::Circle => 4,
        CrosshairShape::Brackets => 5,
        CrosshairShape::Dot => 6,
        CrosshairShape::Png => return Err(ShareCodeError::PngNotSupported),
    };

    let mut p = profile.clone();
    p.clamp_fields();

    let flags = shape_bits
        | if p.center_dot { 1 << 4 } else { 0 }
        | if p.link_lengths { 1 << 5 } else { 0 }
        | if p.dot_round { 1 << 6 } else { 0 }
        | if p.outer_ring { 1 << 7 } else { 0 };

    let ol_and_ring = (p.outline as u8 & 0x07) | (((p.ring_thickness as u8 - 1) & 0x07) << 3);
    let scale_hi = (((p.scale_x >> 8) & 0x03) as u8) | ((((p.scale_y >> 8) & 0x03) as u8) << 2);

    let payload = [
        flags,
        p.length as u8,
        p.effective_length_v() as u8,
        p.thickness as u8,
        p.gap as u8,
        p.rotation as u8,
        p.dot_size as u8,
        p.dot_opacity,
        ol_and_ring,
        p.outline_opacity,
        p.color[0],
        p.color[1],
        p.color[2],
        p.outline_color[0],
        p.outline_color[1],
        p.outline_color[2],
        p.opacity,
        (p.offset_x as i8) as u8,
        (p.offset_y as i8) as u8,
        p.ring_radius as u8,
        (p.scale_x & 0xFF) as u8,
        (p.scale_y & 0xFF) as u8,
        scale_hi,
    ];

    let mut crc_input = [0u8; 24];
    crc_input[0] = VERSION_V3;
    crc_input[1..].copy_from_slice(&payload);
    let checksum = crc8(&crc_input);

    let mut packet = [0u8; 24];
    packet[..23].copy_from_slice(&payload);
    packet[23] = checksum;

    Ok(format!("{PREFIX_V3}{}", encode_b64url(&packet)))
}

/// Decodes and validates an `XH3-`, `XH2-`, or legacy `XH1-` share code, returning an updated copy
/// of `base` while preserving game binding (`display_name`, `executable`, `ocultar_al_apuntar`, `monitor_index`).
pub fn decode_to_profile(
    code: &str,
    base: &CrosshairProfile,
) -> Result<CrosshairProfile, ShareCodeError> {
    let trimmed = code.trim();
    let Some(rest) = trimmed.strip_prefix("XH") else {
        return Err(ShareCodeError::InvalidPrefix);
    };
    let Some((ver_str, body)) = rest.split_once('-') else {
        return Err(ShareCodeError::InvalidPrefix);
    };
    let ver: u8 = ver_str.parse().map_err(|_| ShareCodeError::InvalidPrefix)?;

    match ver {
        VERSION_V1 => decode_v1(body, base),
        VERSION_V2 => decode_v2(body, base),
        VERSION_V3 => decode_v3(body, base),
        other => Err(ShareCodeError::UnsupportedVersion(other)),
    }
}

fn decode_v1(body: &str, base: &CrosshairProfile) -> Result<CrosshairProfile, ShareCodeError> {
    let packet = decode_b64url_exact(body, 12)?;

    let mut crc_input = [0u8; 12];
    crc_input[0] = VERSION_V1;
    crc_input[1..].copy_from_slice(&packet[..11]);
    if crc8(&crc_input) != packet[11] {
        return Err(ShareCodeError::InvalidChecksum);
    }

    let flags = packet[0];
    if (flags & 0xF0) != 0 {
        return Err(ShareCodeError::OutOfRange("flags"));
    }
    let shape = match flags & 0x07 {
        0 => CrosshairShape::Cross,
        1 => CrosshairShape::Dot,
        2 => CrosshairShape::Circle,
        3 => CrosshairShape::TShape,
        _ => return Err(ShareCodeError::OutOfRange("shape")),
    };
    let center_dot = (flags & (1 << 3)) != 0;

    let length = packet[1];
    if !(1..=64).contains(&length) {
        return Err(ShareCodeError::OutOfRange("length"));
    }
    let thickness = packet[2];
    if !(1..=16).contains(&thickness) {
        return Err(ShareCodeError::OutOfRange("thickness"));
    }
    let gap = packet[3];
    if gap > 32 {
        return Err(ShareCodeError::OutOfRange("gap"));
    }
    let outline = packet[4];
    if outline > 6 {
        return Err(ShareCodeError::OutOfRange("outline"));
    }
    let opacity = packet[8];
    if opacity > 100 {
        return Err(ShareCodeError::OutOfRange("opacity"));
    }
    let offset_x = (packet[9] as i8) as i32;
    if !(-100..=100).contains(&offset_x) {
        return Err(ShareCodeError::OutOfRange("offset_x"));
    }
    let offset_y = (packet[10] as i8) as i32;
    if !(-100..=100).contains(&offset_y) {
        return Err(ShareCodeError::OutOfRange("offset_y"));
    }

    let mut out = base.clone();
    out.shape = shape;
    out.length = length as u16;
    out.link_lengths = true;
    out.length_v = length as u16;
    out.thickness = thickness as u16;
    out.gap = gap as u16;
    out.rotation = 0;
    out.center_dot = center_dot;
    out.dot_size = if shape == CrosshairShape::Dot {
        (thickness as u16).clamp(1, 12)
    } else {
        (thickness as u16).clamp(1, 4)
    };
    out.dot_opacity = 100;
    out.dot_round = false;
    out.outline = outline as u16;
    out.outline_opacity = 100;
    out.outline_color = [0, 0, 0];
    out.outer_ring = false;
    out.ring_radius = 16;
    out.ring_thickness = 2;
    out.color = [packet[5], packet[6], packet[7]];
    out.opacity = opacity;
    out.scale_x = 100;
    out.scale_y = 100;
    out.offset_x = offset_x;
    out.offset_y = offset_y;
    out.png_path = None;
    out.png_scale = 100;
    Ok(out)
}

fn decode_v2_fields(
    packet: &[u8],
    base: &CrosshairProfile,
) -> Result<CrosshairProfile, ShareCodeError> {
    let flags = packet[0];
    let shape = match flags & 0x0F {
        0 => CrosshairShape::Cross,
        1 => CrosshairShape::XCross,
        2 => CrosshairShape::TShape,
        3 => CrosshairShape::Chevron,
        4 => CrosshairShape::Circle,
        5 => CrosshairShape::Brackets,
        6 => CrosshairShape::Dot,
        _ => return Err(ShareCodeError::OutOfRange("shape")),
    };
    let center_dot = (flags & (1 << 4)) != 0;
    let link_lengths = (flags & (1 << 5)) != 0;
    let dot_round = (flags & (1 << 6)) != 0;
    let outer_ring = (flags & (1 << 7)) != 0;

    let length = packet[1];
    if !(1..=64).contains(&length) {
        return Err(ShareCodeError::OutOfRange("length"));
    }
    let length_v = packet[2];
    if !(1..=64).contains(&length_v) {
        return Err(ShareCodeError::OutOfRange("length_v"));
    }
    let thickness = packet[3];
    if !(1..=16).contains(&thickness) {
        return Err(ShareCodeError::OutOfRange("thickness"));
    }
    let gap = packet[4];
    if gap > 32 {
        return Err(ShareCodeError::OutOfRange("gap"));
    }
    let rotation = packet[5];
    if rotation > 45 {
        return Err(ShareCodeError::OutOfRange("rotation"));
    }
    let dot_size = packet[6];
    if !(1..=12).contains(&dot_size) {
        return Err(ShareCodeError::OutOfRange("dot_size"));
    }
    let dot_opacity = packet[7];
    if dot_opacity > 100 {
        return Err(ShareCodeError::OutOfRange("dot_opacity"));
    }
    let ol_and_ring = packet[8];
    if (ol_and_ring & 0xC0) != 0 {
        return Err(ShareCodeError::OutOfRange("outline_ring_flags"));
    }
    let outline = ol_and_ring & 0x07;
    if outline > 6 {
        return Err(ShareCodeError::OutOfRange("outline"));
    }
    let ring_thickness = ((ol_and_ring >> 3) & 0x07) + 1;
    let outline_opacity = packet[9];
    if outline_opacity > 100 {
        return Err(ShareCodeError::OutOfRange("outline_opacity"));
    }
    let opacity = packet[16];
    if opacity > 100 {
        return Err(ShareCodeError::OutOfRange("opacity"));
    }
    let offset_x = (packet[17] as i8) as i32;
    if !(-100..=100).contains(&offset_x) {
        return Err(ShareCodeError::OutOfRange("offset_x"));
    }
    let offset_y = (packet[18] as i8) as i32;
    if !(-100..=100).contains(&offset_y) {
        return Err(ShareCodeError::OutOfRange("offset_y"));
    }
    let ring_radius = packet[19];
    if !(6..=48).contains(&ring_radius) {
        return Err(ShareCodeError::OutOfRange("ring_radius"));
    }

    let mut out = base.clone();
    out.shape = shape;
    out.length = length as u16;
    out.link_lengths = link_lengths;
    out.length_v = if link_lengths {
        length as u16
    } else {
        length_v as u16
    };
    out.thickness = thickness as u16;
    out.gap = gap as u16;
    out.rotation = rotation as u16;
    out.center_dot = center_dot;
    out.dot_size = dot_size as u16;
    out.dot_opacity = dot_opacity;
    out.dot_round = dot_round;
    out.outline = outline as u16;
    out.outline_opacity = outline_opacity;
    out.outline_color = [packet[13], packet[14], packet[15]];
    out.outer_ring = outer_ring;
    out.ring_radius = ring_radius as u16;
    out.ring_thickness = ring_thickness as u16;
    out.color = [packet[10], packet[11], packet[12]];
    out.opacity = opacity;
    out.scale_x = 100;
    out.scale_y = 100;
    out.offset_x = offset_x;
    out.offset_y = offset_y;
    out.png_path = None;
    out.png_scale = 100;
    Ok(out)
}

fn decode_v2(body: &str, base: &CrosshairProfile) -> Result<CrosshairProfile, ShareCodeError> {
    let packet = decode_b64url_exact(body, 21)?;

    let mut crc_input = [0u8; 21];
    crc_input[0] = VERSION_V2;
    crc_input[1..].copy_from_slice(&packet[..20]);
    if crc8(&crc_input) != packet[20] {
        return Err(ShareCodeError::InvalidChecksum);
    }

    decode_v2_fields(&packet[..20], base)
}

fn decode_v3(body: &str, base: &CrosshairProfile) -> Result<CrosshairProfile, ShareCodeError> {
    let packet = decode_b64url_exact(body, 24)?;

    let mut crc_input = [0u8; 24];
    crc_input[0] = VERSION_V3;
    crc_input[1..].copy_from_slice(&packet[..23]);
    if crc8(&crc_input) != packet[23] {
        return Err(ShareCodeError::InvalidChecksum);
    }

    let mut out = decode_v2_fields(&packet[..20], base)?;

    let scale_hi = packet[22];
    if (scale_hi & 0xF0) != 0 {
        return Err(ShareCodeError::OutOfRange("scale_flags"));
    }
    let scale_x = (packet[20] as u16) | (((scale_hi & 0x03) as u16) << 8);
    if !(25..=300).contains(&scale_x) {
        return Err(ShareCodeError::OutOfRange("scale_x"));
    }
    let scale_y = (packet[21] as u16) | ((((scale_hi >> 2) & 0x03) as u16) << 8);
    if !(25..=300).contains(&scale_y) {
        return Err(ShareCodeError::OutOfRange("scale_y"));
    }
    out.scale_x = scale_x;
    out.scale_y = scale_y;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_xh3_all_vector_shapes_and_anisotropic_scales() {
        let base = CrosshairProfile {
            display_name: "CS2".to_string(),
            executable: "cs2.exe".to_string(),
            ocultar_al_apuntar: true,
            monitor_index: 1,
            ..Default::default()
        };

        let scales = [
            (25u16, 300u16),
            (280, 40),
            (256, 255),
            (100, 220),
            (55, 100),
            (300, 25),
            (175, 85),
        ];

        for (i, shape) in [
            CrosshairShape::Cross,
            CrosshairShape::XCross,
            CrosshairShape::TShape,
            CrosshairShape::Chevron,
            CrosshairShape::Circle,
            CrosshairShape::Brackets,
            CrosshairShape::Dot,
        ]
        .into_iter()
        .enumerate()
        {
            let mut src = base.clone();
            src.shape = shape;
            src.link_lengths = i % 2 == 0;
            src.length = 6 + (i as u16) * 4;
            src.length_v = if src.link_lengths {
                src.length
            } else {
                src.length + 5
            };
            src.thickness = 1 + (i as u16);
            src.gap = (i as u16) * 3;
            src.rotation = (i as u16) * 6;
            src.center_dot = i % 2 == 0;
            src.dot_size = 1 + (i as u16);
            src.dot_opacity = 40 + (i as u8) * 8;
            src.dot_round = i % 2 == 1;
            src.outline = (i as u16) % 5;
            src.outline_opacity = 55 + (i as u8) * 5;
            src.outline_color = [0x10 * (i as u8 + 1), 0x20, 0x30];
            src.outer_ring = i % 2 == 0;
            src.ring_radius = 12 + (i as u16) * 3;
            src.ring_thickness = 1 + (i as u16 % 4);
            src.color = [0x11 * (i as u8 + 1), 0xFF, 0x88];
            src.opacity = 60 + (i as u8) * 5;
            src.scale_x = scales[i].0;
            src.scale_y = scales[i].1;
            src.offset_x = -18 + (i as i32) * 5;
            src.offset_y = 21 - (i as i32) * 6;

            let code = encode_profile(&src).expect("XH3 vector encode succeeds");
            assert!(code.starts_with("XH3-"));
            assert_eq!(code.len(), 36);

            let decoded = decode_to_profile(&format!("  {code}  "), &base)
                .expect("valid XH3 code decodes cleanly");
            assert_eq!(decoded, src);
        }
    }

    #[test]
    fn decodes_legacy_xh2_codes_with_default_scales() {
        let base = CrosshairProfile::default();
        let payload = [
            0x04u8, // Circle, no center_dot/outer_ring
            10, 10, 2, 4, 0, 2, 100, 1, 100, 0x2B, 0xFF, 0x88, 0, 0, 0, 90, 2, (-3i8) as u8, 16,
        ];
        let mut crc_in = [0u8; 21];
        crc_in[0] = VERSION_V2;
        crc_in[1..].copy_from_slice(&payload);
        let mut packet = [0u8; 21];
        packet[..20].copy_from_slice(&payload);
        packet[20] = crc8(&crc_in);
        let legacy_code = format!("XH2-{}", encode_b64url(&packet));

        let decoded = decode_to_profile(&legacy_code, &base).expect("XH2 decodes cleanly");
        assert_eq!(decoded.shape, CrosshairShape::Circle);
        assert_eq!(decoded.scale_x, 100);
        assert_eq!(decoded.scale_y, 100);
        assert_eq!(decoded.offset_x, 2);
        assert_eq!(decoded.offset_y, -3);
    }

    #[test]
    fn decodes_legacy_xh1_codes_with_backwards_compatibility() {
        let base = CrosshairProfile::default();
        // Construct a valid XH1 packet directly: Cross, dot=true, len=5, thick=2, gap=3, ol=0, #2BFF88, op=100, off=(0,0)
        let payload = [0x08u8, 5, 2, 3, 0, 0x2B, 0xFF, 0x88, 100, 0, 0];
        let mut crc_in = [0u8; 12];
        crc_in[0] = VERSION_V1;
        crc_in[1..].copy_from_slice(&payload);
        let mut packet = [0u8; 12];
        packet[..11].copy_from_slice(&payload);
        packet[11] = crc8(&crc_in);
        let legacy_code = format!("XH1-{}", encode_b64url(&packet));

        let decoded = decode_to_profile(&legacy_code, &base).expect("XH1 decodes cleanly");
        assert_eq!(decoded.shape, CrosshairShape::Cross);
        assert_eq!(decoded.length, 5);
        assert_eq!(decoded.length_v, 5);
        assert_eq!(decoded.thickness, 2);
        assert_eq!(decoded.gap, 3);
        assert_eq!(decoded.color, [0x2B, 0xFF, 0x88]);
        assert!(decoded.center_dot);
        assert!(!decoded.outer_ring);
        assert_eq!(decoded.scale_x, 100);
        assert_eq!(decoded.scale_y, 100);
    }

    #[test]
    fn png_profile_is_rejected_on_encode() {
        let mut p = CrosshairProfile::default();
        p.shape = CrosshairShape::Png;
        assert_eq!(encode_profile(&p), Err(ShareCodeError::PngNotSupported));
    }

    #[test]
    fn rejects_bad_prefix_version_format_and_checksum() {
        let base = CrosshairProfile::default();
        let valid = encode_profile(&base).unwrap();

        assert_eq!(
            decode_to_profile("BAD-AAAAAAAAAAAA", &base),
            Err(ShareCodeError::InvalidPrefix)
        );
        assert_eq!(
            decode_to_profile(&valid.replacen("XH3-", "XH4-", 1), &base),
            Err(ShareCodeError::UnsupportedVersion(4))
        );
        assert_eq!(
            decode_to_profile("XH3-SHORT", &base),
            Err(ShareCodeError::InvalidFormat)
        );

        let mut chars: Vec<char> = valid.chars().collect();
        let last = chars.last_mut().unwrap();
        *last = if *last == 'A' { 'B' } else { 'A' };
        let tampered: String = chars.into_iter().collect();
        assert_eq!(
            decode_to_profile(&tampered, &base),
            Err(ShareCodeError::InvalidChecksum)
        );
    }

    #[test]
    fn rejects_out_of_range_xh3_scales_even_with_valid_checksum() {
        let base = CrosshairProfile::default();
        let make_xh3 = |sx: u16, sy: u16| -> String {
            let mut packet = [0u8; 24];
            packet[1] = 10;
            packet[2] = 10;
            packet[3] = 2;
            packet[6] = 2;
            packet[19] = 16;
            packet[20] = (sx & 0xFF) as u8;
            packet[21] = (sy & 0xFF) as u8;
            packet[22] = (((sx >> 8) & 0x03) as u8) | ((((sy >> 8) & 0x03) as u8) << 2);
            let mut crc_in = [0u8; 24];
            crc_in[0] = VERSION_V3;
            crc_in[1..].copy_from_slice(&packet[..23]);
            packet[23] = crc8(&crc_in);
            format!("XH3-{}", encode_b64url(&packet))
        };

        assert_eq!(
            decode_to_profile(&make_xh3(20, 100), &base),
            Err(ShareCodeError::OutOfRange("scale_x"))
        );
        assert_eq!(
            decode_to_profile(&make_xh3(100, 320), &base),
            Err(ShareCodeError::OutOfRange("scale_y"))
        );
    }

    #[test]
    fn rejects_out_of_range_xh2_payload_even_with_valid_checksum() {
        let base = CrosshairProfile::default();
        let mut packet = [0u8; 21];
        packet[0] = 0; // Cross
        packet[1] = 0; // Invalid length (must be 1..=64)
        packet[2] = 10;
        packet[3] = 2;
        packet[6] = 2;
        packet[19] = 16;
        let mut crc_in = [0u8; 21];
        crc_in[0] = VERSION_V2;
        crc_in[1..].copy_from_slice(&packet[..20]);
        packet[20] = crc8(&crc_in);

        let forged = format!("XH2-{}", encode_b64url(&packet));
        assert_eq!(
            decode_to_profile(&forged, &base),
            Err(ShareCodeError::OutOfRange("length"))
        );
    }
}
