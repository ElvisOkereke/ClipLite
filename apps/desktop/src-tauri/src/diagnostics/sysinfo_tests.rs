use super::*;

fn gpu(vendor: GpuVendor, drives_display: bool) -> GpuInfo {
    GpuInfo { vendor, name: format!("{vendor:?} GPU"), driver_version: "1.2.3.4".into(), drives_display }
}

fn display(adapter_index: usize, primary: bool) -> DisplayInfo {
    DisplayInfo { width: 1920, height: 1080, refresh_hz: 144.0, scale: 1.0, adapter_index, primary }
}

#[test]
fn vendor_from_pci_id() {
    assert_eq!(super::vendor_from_pci_id(0x10DE), GpuVendor::Nvidia);
    assert_eq!(super::vendor_from_pci_id(0x1002), GpuVendor::Amd);
    assert_eq!(super::vendor_from_pci_id(0x8086), GpuVendor::Intel);
    assert_eq!(super::vendor_from_pci_id(0x1414), GpuVendor::Other, "Microsoft Basic Render");
    assert_eq!(super::vendor_from_pci_id(0), GpuVendor::Other);
}

#[test]
fn encoder_vendor_from_name() {
    assert_eq!(encoder_vendor("h264_nvenc"), Some(GpuVendor::Nvidia));
    assert_eq!(encoder_vendor("hevc_amf"), Some(GpuVendor::Amd));
    assert_eq!(encoder_vendor("h264_qsv"), Some(GpuVendor::Intel));
    assert_eq!(encoder_vendor("libx264"), None);
}

#[test]
fn hybrid_flag() {
    // Laptop: Intel iGPU drives the panel, NVENC encodes on the dGPU.
    let laptop = [gpu(GpuVendor::Intel, true), gpu(GpuVendor::Nvidia, false)];
    assert!(super::hybrid_flag(&laptop, &[display(0, true)], "h264_nvenc"));
    // Same laptop encoding with QSV on the display GPU: not hybrid.
    assert!(!super::hybrid_flag(&laptop, &[display(0, true)], "h264_qsv"));
    // Single GPU: never hybrid.
    assert!(!super::hybrid_flag(&[gpu(GpuVendor::Nvidia, true)], &[display(0, true)], "h264_nvenc"));
    // Desktop with two GPUs, primary on the encoding one.
    let desk = [gpu(GpuVendor::Nvidia, true), gpu(GpuVendor::Intel, true)];
    assert!(!super::hybrid_flag(&desk, &[display(1, false), display(0, true)], "h264_nvenc"));
    assert!(super::hybrid_flag(&desk, &[display(0, false), display(1, true)], "h264_nvenc"));
    // Software encoding has no encoding adapter.
    assert!(!super::hybrid_flag(&laptop, &[display(0, true)], "libx264"));
    // No primary display known.
    assert!(!super::hybrid_flag(&laptop, &[], "h264_nvenc"));
}

#[test]
fn umd_version_formats_four_words() {
    // 31.0.15.3699 packed as 16-bit words.
    let v: i64 = (31 << 48) | (15 << 16) | 3699;
    assert_eq!(umd_version_string(v), "31.0.15.3699");
}
