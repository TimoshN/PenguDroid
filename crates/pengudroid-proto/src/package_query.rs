//! In-process ABI between the ART host (Parcel writer) and Binder shim.
//! The selector represents fields we actually marshal, not all PackageManager
//! flags. Match-only flags and unrelated high bits do not select extra fields.

pub const GET_SIGNATURES: u64 = 0x40;
pub const GET_META_DATA: u64 = 0x80;
pub const GET_SIGNING_CERTIFICATES: u64 = 0x0800_0000;

pub const PACKAGE_FLAGS: [u64; 8] = [
    0,
    GET_META_DATA,
    GET_SIGNATURES,
    GET_SIGNATURES | GET_META_DATA,
    GET_SIGNING_CERTIFICATES,
    GET_SIGNING_CERTIFICATES | GET_META_DATA,
    GET_SIGNING_CERTIFICATES | GET_SIGNATURES,
    GET_SIGNING_CERTIFICATES | GET_SIGNATURES | GET_META_DATA,
];

/// PackageInfo variants followed by ApplicationInfo without/with metadata.
pub const COUNT: usize = PACKAGE_FLAGS.len() + 2;

pub fn index(application: bool, flags: u64) -> usize {
    let metadata = usize::from(flags & GET_META_DATA != 0);
    if application {
        return PACKAGE_FLAGS.len() + metadata;
    }
    metadata
        | (usize::from(flags & GET_SIGNATURES != 0) << 1)
        | (usize::from(flags & GET_SIGNING_CERTIFICATES != 0) << 2)
}

/// Borrowed only for the synchronous publication call, never sent over IPC.
#[repr(C)]
pub struct Parcel {
    pub data: *const u8,
    pub len: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_query_selectors_ignore_unrelated_flags() {
        for (slot, &flags) in PACKAGE_FLAGS.iter().enumerate() {
            for other in [0, 0x1000_0000, 1 << 40] {
                assert_eq!(index(false, flags | other), slot);
                assert_eq!(index(true, flags | other), PACKAGE_FLAGS.len() + slot % 2);
            }
        }
    }
}
