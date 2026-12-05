//! Mac: OS の版・PC のメモリ・Metal の GPU を調べる。

use objc2_foundation::NSProcessInfo;
use objc2_metal::{MTLCreateSystemDefaultDevice, MTLDevice};

use super::{Gpu, MB, Machine};

/// 配っている ONNX Runtime が作られた版（.cargo/config.toml の MACOSX_DEPLOYMENT_TARGET と同じ。CoreML の MLProgram 形式も 13 から）。
const MIN_VERSION: (isize, isize) = (13, 4);

pub fn probe() -> Result<Machine, Vec<String>> {
    let info = NSProcessInfo::processInfo();
    let v = info.operatingSystemVersion();
    let os = format!("macOS {}.{}.{}", v.majorVersion, v.minorVersion, v.patchVersion);
    if (v.majorVersion, v.minorVersion) < MIN_VERSION {
        let (major, minor) = MIN_VERSION;
        return Err(vec![format!("この macOS（{os}）では動きません。macOS {major}.{minor} 以降にしてください")]);
    }
    let system_memory_mb = info.physicalMemory() / MB;
    let Some(device) = MTLCreateSystemDefaultDevice() else {
        return Err(vec!["Metal で使える GPU が見つかりません".to_owned()]);
    };
    let memory_mb = device.recommendedMaxWorkingSetSize() / MB;
    let gpu = Gpu {
        name: device.name().to_string(),
        memory_mb,
        detail: format!(
            "GPU に勧められるメモリ {memory_mb} MB{}",
            if device.hasUnifiedMemory() { "（PC のメモリと共有）" } else { "" }
        ),
        ..Gpu::default()
    };
    Ok(Machine { os, os_build: 0, system_memory_mb, gpus: vec![gpu], gpu: None })
}

/// Mac の端末は色の符号をそのまま使える。
pub fn enable_console_colors() -> bool {
    true
}

/// Mac でダブルクリックした時の端末の窓は、エラーで終わっても閉じないので、待たない。
pub fn pause_if_own_console() {}

/// Mac の文は UTF-8 だけ。
pub fn decode_legacy(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(bytes)
}
