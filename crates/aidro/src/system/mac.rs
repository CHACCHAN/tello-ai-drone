//! Mac: OS の版・PC のメモリ・Metal の GPU を調べる。

use objc2_foundation::NSProcessInfo;
use objc2_metal::{MTLCreateSystemDefaultDevice, MTLDevice};

use super::{Gpu, MB, Machine};

/// CoreML の MLProgram 形式と、配っている ONNX Runtime が動く版。
const MIN_MAJOR: isize = 13;

pub fn probe() -> Result<Machine, Vec<String>> {
    let info = NSProcessInfo::processInfo();
    let v = info.operatingSystemVersion();
    let os = format!("macOS {}.{}.{}", v.majorVersion, v.minorVersion, v.patchVersion);
    if v.majorVersion < MIN_MAJOR {
        return Err(vec![format!("この macOS（{os}）では動きません。macOS {MIN_MAJOR} 以降にしてください")]);
    }
    let system_memory_mb = info.physicalMemory() / MB;
    let Some(device) = MTLCreateSystemDefaultDevice() else {
        return Err(vec!["Metal で使える GPU が見つかりません".to_owned()]);
    };
    let memory_mb = device.recommendedMaxWorkingSetSize() / MB;
    let gpu = Gpu {
        name: device.name().to_string(),
        vendor_id: 0,
        memory_mb,
        detail: format!(
            "GPU に勧められるメモリ {memory_mb} MB{}",
            if device.hasUnifiedMemory() { "（PC のメモリと共有）" } else { "" }
        ),
    };
    Ok(Machine { os, os_build: 0, system_memory_mb, gpu: Some(gpu) })
}

/// Mac の端末は色の符号をそのまま使える。
pub fn enable_console_colors() -> bool {
    true
}

/// Mac でダブルクリックした時の端末の窓は、エラーで終わっても閉じないので、待たない。
pub fn pause_if_own_console() {}
