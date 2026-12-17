//! API 37 ActivityManager.getMemoryInfo(out MemoryInfo).
//! Only the Linux host knows the current available memory. Do not infer it
//! from ART's per-process heap limit or the synthetic Android build profile.

use super::{after_interface_token, handle_for, require_api37, Reply, TransactionData};

// Measured with IActivityManager.Stub.TRANSACTION_getMemoryInfo on API 37.
const GET_MEMORY_INFO: u32 = 85;

#[derive(Debug, PartialEq)]
struct Memory {
    total: u64,
    available: u64,
    free: u64,
}

impl Memory {
    fn from_meminfo(text: &str) -> Option<Self> {
        let mut total = None;
        let mut available = None;
        let mut free = None;
        for line in text.lines() {
            let mut fields = line.split_whitespace();
            let slot = match fields.next() {
                Some("MemTotal:") => &mut total,
                Some("MemAvailable:") => &mut available,
                Some("MemFree:") => &mut free,
                _ => continue,
            };
            let kb = fields.next()?.parse::<u64>().ok()?;
            if fields.next()? != "kB" {
                return None;
            }
            *slot = Some(kb.checked_mul(1024)?);
        }
        let total = total.filter(|&n| n > 0 && n <= i64::MAX as u64)?;
        let free = free?.min(total);
        Some(Self {
            total,
            available: available.unwrap_or(free).clamp(free, total),
            free,
        })
    }

    fn host() -> Option<Self> {
        if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
            if let Some(memory) = Self::from_meminfo(&text) {
                return Some(memory);
            }
        }
        // Some sandboxes hide procfs. Scale in u64 even on ARM32.
        let mut info = std::mem::MaybeUninit::<libc::sysinfo>::uninit();
        // SAFETY: sysinfo initializes the entire structure on success.
        if unsafe { libc::sysinfo(info.as_mut_ptr()) } != 0 {
            return None;
        }
        let info = unsafe { info.assume_init() };
        let unit = u64::from(info.mem_unit);
        let total = (info.totalram as u64).checked_mul(unit)?;
        let free = (info.freeram as u64).checked_mul(unit)?.min(total);
        (total > 0).then_some(Self {
            total,
            available: free,
            free,
        })
    }

    fn parcel(&self) -> Vec<u8> {
        // API 37 MemoryInfo.writeToParcel: five longs, one 32-bit boolean,
        // then four LMK thresholds. There is no Android low-memory killer on
        // the host. Use a conservative low-water mark for the public fields
        // and leave the private per-process-class thresholds unspecified.
        let threshold = (self.total / 16).min(256 * 1024 * 1024);
        let mut out = Vec::with_capacity(84);
        out.extend_from_slice(&0i32.to_ne_bytes()); // EX_NONE
        out.extend_from_slice(&1i32.to_ne_bytes()); // out parcelable present
        for bytes in [self.total, self.available, self.free, self.total, threshold] {
            out.extend_from_slice(&bytes.to_ne_bytes());
        }
        out.extend_from_slice(&i32::from(self.available < threshold).to_ne_bytes());
        out.extend_from_slice(&[0; 4 * 8]);
        out
    }
}

pub(super) unsafe fn transaction(tr: &TransactionData) -> Option<Reply> {
    if tr.code != GET_MEMORY_INFO || tr.target_handle != handle_for("activity") || tr.data_ptr == 0
    {
        return None;
    }
    // SAFETY: make_reply borrows a live transaction for this call.
    let data =
        unsafe { std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize) };
    if !after_interface_token(data, "android.app.IActivityManager")?.is_empty() {
        return None;
    }
    require_api37().ok()?;
    Some(Reply {
        parcel: Memory::host()?.parcel(),
        objects: Vec::new(),
        flags: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::super::aidl_interface_token;
    use super::*;

    #[test]
    fn memory_info_reports_bytes_above_32_bits_in_framework_order() {
        let memory = Memory::from_meminfo(
            "MemTotal: 8388608 kB\nMemFree: 1024 kB\nBuffers: 4 kB\nMemAvailable: 524288 kB\n",
        )
        .unwrap();
        let data = memory.parcel();
        assert_eq!(data.len(), 84);
        let long = |i| u64::from_ne_bytes(data[i..i + 8].try_into().unwrap());
        assert_eq!(long(8), 8u64 << 30);
        assert_eq!(long(16), 512 << 20);
        assert_eq!(long(24), 1 << 20);
        assert_eq!(long(32), 8u64 << 30);
        assert_eq!(long(40), 256 << 20);
        assert_eq!(&data[48..], &[0; 36]);
    }

    #[test]
    fn memory_info_falls_back_to_free_on_old_kernels_and_rejects_bad_units() {
        let memory = Memory::from_meminfo("MemTotal: 2097152 kB\nMemFree: 128 kB").unwrap();
        assert_eq!(memory.available, 128 * 1024);
        assert_eq!(&memory.parcel()[48..52], &1i32.to_ne_bytes());
        assert!(Memory::from_meminfo("MemTotal: 1 MB\nMemFree: 1 kB").is_none());
        assert!(Memory::from_meminfo("MemFree: 10 kB").is_none());
    }

    #[test]
    fn memory_info_requires_exact_activity_request() {
        let check = |data: &[u8]| {
            let tr = TransactionData {
                target_handle: handle_for("activity"),
                code: GET_MEMORY_INFO,
                data_ptr: data.as_ptr() as u64,
                data_size: data.len() as u64,
                ..TransactionData::default()
            };
            unsafe { transaction(&tr) }
        };
        let mut data = aidl_interface_token("android.app.IActivityManager");
        let reply = check(&data).unwrap();
        assert_eq!(&reply.parcel[4..8], &1i32.to_ne_bytes());
        assert!(reply.objects.is_empty());
        data.extend_from_slice(&0u32.to_ne_bytes());
        assert!(check(&data).is_none());
        assert!(check(&aidl_interface_token("android.app.IActivityTaskManager")).is_none());
    }
}
