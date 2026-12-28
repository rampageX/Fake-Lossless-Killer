use std::path::Path;
pub fn detect(root: &Path) -> (String, usize) {
    let cores = std::thread::available_parallelism().map(|v| v.get()).unwrap_or(2);
    #[cfg(windows)]
    { windows(root, cores) }
    #[cfg(not(windows))]
    { let _ = root; ("未知设备".to_owned(), cores.min(2)) }
}

#[cfg(windows)]
fn windows(root: &Path, cores: usize) -> (String, usize) {
    use std::{ffi::c_void, fs::OpenOptions, os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle}};
    #[link(name="kernel32")]
    extern "system" {
        fn GetVolumePathNameW(file: *const u16, volume: *mut u16, len: u32) -> i32;
        fn GetVolumeNameForVolumeMountPointW(path: *const u16, name: *mut u16, len: u32) -> i32;
        fn GetDriveTypeW(root: *const u16) -> u32;
        fn DeviceIoControl(handle: *mut c_void, code: u32, input: *const c_void, input_len: u32,
            output: *mut c_void, output_len: u32, returned: *mut u32, overlapped: *mut c_void) -> i32;
    }
    let fallback = || ("未知设备".to_owned(), cores.min(2));
    let original = root.to_string_lossy();
    if original.starts_with(r"\\?\UNC\") || (original.starts_with(r"\\") && !original.starts_with(r"\\?\")) {
        return ("网络共享".to_owned(), cores.min(2));
    }
    let wide: Vec<u16> = root.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut volume = [0u16; 32768];
    if unsafe { GetVolumePathNameW(wide.as_ptr(), volume.as_mut_ptr(), volume.len() as u32) } == 0 {
        return fallback();
    }
    let typ = unsafe { GetDriveTypeW(volume.as_ptr()) };
    if typ == 4 { return ("网络共享".to_owned(), cores.min(2)); }
    let mut name = [0u16; 1024];
    if unsafe { GetVolumeNameForVolumeMountPointW(volume.as_ptr(), name.as_mut_ptr(), name.len() as u32) } == 0 {
        return fallback();
    }
    let n = name.iter().position(|x| *x == 0).unwrap_or(name.len());
    let name = String::from_utf16_lossy(&name[..n]);
    let device = name.trim_end_matches('\\');
    let Ok(file) = OpenOptions::new().access_mode(0).share_mode(7).open(device) else { return fallback() };
    let query = |property: u32, output: &mut [u8]| -> bool {
        // STORAGE_PROPERTY_QUERY: PropertyId, QueryType=PropertyStandardQuery, padding.
        let input = [property, 0u32, 0u32];
        let mut bytes = 0;
        unsafe { DeviceIoControl(file.as_raw_handle(), 0x002d1400, input.as_ptr().cast(),
            12, output.as_mut_ptr().cast(), output.len() as u32, &mut bytes, std::ptr::null_mut()) != 0 && bytes >= 9 }
    };
    let mut seek = [0u8; 64];
    if !query(7, &mut seek) { return fallback(); }
    if seek[8] != 0 { return ("HDD".to_owned(), cores.min(2)); }
    let mut descriptor = [0u8; 1024];
    let nvme = query(0, &mut descriptor) && u32::from_le_bytes(descriptor[28..32].try_into().unwrap()) == 17;
    if nvme { ("NVMe SSD".to_owned(), cores.min(16)) } else { ("SSD".to_owned(), cores.min(8)) }
}
