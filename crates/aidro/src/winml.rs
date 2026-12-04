//! Windows ML の実行の部品（EP）の目録。Microsoft.Windows.AI.MachineLearning.dll の C の API
//! （WinMLEpCatalog.h。Windows ML の NuGet パッケージの include/ にある）を、実行の時に読み込んで呼ぶ。
//!
//! 目録は、この PC のハードウェアに合う GPU の会社の部品（NVIDIA の TensorRT RTX・Intel の OpenVINO・AMD など）を並べ、
//! 頼むと Windows がダウンロードして用意する（Windows 11 24H2 以降）。用意できた部品の DLL を ONNX Runtime に登録して使う。

use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use libloading::Library;

type Hresult = i32;
type Handle = *mut c_void;

#[repr(C)]
struct EpInfo {
    name: *const c_char,
    version: *const c_char,
    package_family_name: *const c_char,
    library_path: *const c_char,
    package_root_path: *const c_char,
    ready_state: i32,
    certification: i32,
}

/// WinMLEpReadyState
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadyState {
    Ready,
    NotReady,
    NotPresent,
}

#[derive(Debug, Clone)]
pub struct Provider {
    pub name: String,
    pub version: String,
    pub ready: ReadyState,
    /// Microsoft が認めた部品か（WinMLEpCertification_Certified）
    pub certified: bool,
}

type EnumCallback = unsafe extern "system" fn(ep: Handle, info: *const EpInfo, context: *mut c_void) -> i32;
type CatalogCreate = unsafe extern "system" fn(catalog: *mut Handle) -> Hresult;
type CatalogRelease = unsafe extern "system" fn(catalog: Handle);
type CatalogEnum = unsafe extern "system" fn(catalog: Handle, callback: EnumCallback, context: *mut c_void) -> Hresult;
type CatalogFind =
    unsafe extern "system" fn(catalog: Handle, name: *const c_char, family: *const c_char, ep: *mut Handle) -> Hresult;
type EpEnsureReady = unsafe extern "system" fn(ep: Handle) -> Hresult;
type EpPathSize = unsafe extern "system" fn(ep: Handle, size: *mut usize) -> Hresult;
type EpPath = unsafe extern "system" fn(ep: Handle, size: usize, buffer: *mut c_char, used: *mut usize) -> Hresult;

fn text(p: *const c_char) -> String {
    if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() }
}

fn check(hr: Hresult, what: &str) -> Result<()> {
    if hr < 0 {
        bail!("{what} に失敗しました（HRESULT 0x{:08X}）", hr as u32);
    }
    Ok(())
}

unsafe extern "system" fn collect(_ep: Handle, info: *const EpInfo, context: *mut c_void) -> i32 {
    // SAFETY: context は providers() が渡した Vec、info は呼ぶ間だけ有効
    let (list, info) = unsafe { (&mut *context.cast::<Vec<Provider>>(), &*info) };
    list.push(Provider {
        name: text(info.name),
        version: text(info.version),
        ready: match info.ready_state {
            0 => ReadyState::Ready,
            1 => ReadyState::NotReady,
            _ => ReadyState::NotPresent,
        },
        certified: info.certification == 1,
    });
    1 // 続ける
}

pub struct Catalog {
    lib: Library,
    handle: Handle,
}

impl Catalog {
    /// dll（Microsoft.Windows.AI.MachineLearning.dll）を読み込み、目録を開く。
    pub fn open(dll: &Path) -> Result<Self> {
        // SAFETY: Microsoft の DLL。読み込みの時に動くコードは、その DLL の初期化だけ
        let lib = unsafe { Library::new(dll) }.with_context(|| format!("{} を読み込めません", dll.display()))?;
        let mut handle: Handle = std::ptr::null_mut();
        unsafe {
            let create = lib.get::<CatalogCreate>(b"WinMLEpCatalogCreate\0")?;
            check(create(&mut handle), "WinMLEpCatalogCreate")?;
        }
        Ok(Self { lib, handle })
    }

    /// 目録にある部品（この PC に合う物）。
    pub fn providers(&self) -> Result<Vec<Provider>> {
        let mut list: Vec<Provider> = Vec::new();
        unsafe {
            let enumerate = self.lib.get::<CatalogEnum>(b"WinMLEpCatalogEnumProviders\0")?;
            check(enumerate(self.handle, collect, (&raw mut list).cast()), "WinMLEpCatalogEnumProviders")?;
        }
        Ok(list)
    }

    /// 部品を用意してもらい（無ければ Windows がダウンロードする。終わるまで待つ）、その DLL の場所を返す。
    pub fn ensure_ready(&self, name: &str) -> Result<PathBuf> {
        let cname = std::ffi::CString::new(name)?;
        unsafe {
            let find = self.lib.get::<CatalogFind>(b"WinMLEpCatalogFindProvider\0")?;
            let ensure = self.lib.get::<EpEnsureReady>(b"WinMLEpEnsureReady\0")?;
            let path_size = self.lib.get::<EpPathSize>(b"WinMLEpGetLibraryPathSize\0")?;
            let path = self.lib.get::<EpPath>(b"WinMLEpGetLibraryPath\0")?;
            let mut ep: Handle = std::ptr::null_mut();
            check(find(self.handle, cname.as_ptr(), std::ptr::null(), &mut ep), "WinMLEpCatalogFindProvider")?;
            check(ensure(ep), "WinMLEpEnsureReady")?;
            let mut size = 0usize;
            check(path_size(ep, &mut size), "WinMLEpGetLibraryPathSize")?;
            let mut buffer = vec![0u8; size.max(1)];
            let mut used = 0usize;
            check(path(ep, buffer.len(), buffer.as_mut_ptr().cast(), &mut used), "WinMLEpGetLibraryPath")?;
            let end = buffer.iter().position(|&b| b == 0).unwrap_or(buffer.len());
            Ok(PathBuf::from(String::from_utf8_lossy(&buffer[..end]).into_owned()))
        }
    }
}

impl Drop for Catalog {
    fn drop(&mut self) {
        if let Ok(release) = unsafe { self.lib.get::<CatalogRelease>(b"WinMLEpCatalogRelease\0") } {
            unsafe { release(self.handle) };
        }
    }
}
