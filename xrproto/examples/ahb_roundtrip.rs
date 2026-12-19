//! Diagnostic: passes AHardwareBuffers over a SOCK_SEQPACKET pair the way the runtime and
//! AstraVR do (a message, then one handle per image), and reports what arrives.
//! Run on a device: adb push, then adb shell /data/local/tmp/ahb_roundtrip

#[cfg(target_os = "android")]
fn main() {
    use astravr_xrproto::{self as proto, ahb, Message};
    use std::os::fd::RawFd;
    let mut sv = [0 as RawFd; 2];
    assert_eq!(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET, 0, sv.as_mut_ptr()) }, 0);
    let desc = ahb::AHardwareBuffer_Desc {
        width: 64,
        height: 64,
        layers: 1,
        format: ahb::FORMAT_R8G8B8A8_UNORM,
        usage: ahb::USAGE_GPU_SAMPLED_IMAGE | ahb::USAGE_GPU_COLOR_OUTPUT,
        ..Default::default()
    };
    let mut bufs = Vec::new();
    for _ in 0..3 {
        let mut b = std::ptr::null_mut();
        let r = unsafe { ahb::AHardwareBuffer_allocate(&desc, &mut b) };
        println!("allocate: {r}");
        bufs.push(b);
    }
    let m = proto::Swapchain { kind: proto::kind::SWAPCHAIN, id: 1, width: 64, height: 64, images: 3, stored_srgb: 0 };
    proto::send_message(sv[0], &m, &[]).unwrap();
    for &b in &bufs {
        let r = unsafe { ahb::AHardwareBuffer_sendHandleToUnixSocket(b, sv[0]) };
        println!("send handle: {r}");
    }
    let mut buf = vec![0u8; 4096];
    let (n, _) = proto::recv(sv[1], &mut buf).unwrap();
    println!("header: {n} bytes, kind {:?}", proto::kind_of(&buf[..n]));
    let mode = std::env::args().nth(1).unwrap_or_default();
    for i in 0..3 {
        if mode == "raw" {
            let (n, fds) = proto::recv(sv[1], &mut buf).unwrap();
            let w = u32::from_ne_bytes(buf[..4].try_into().unwrap());
            println!("packet {i}: {n} bytes, {} fds, first word 0x{w:08x} ({:?})", fds.len(), String::from_utf8_lossy(&w.to_be_bytes()));
        } else {
            let mut out = std::ptr::null_mut();
            let r = unsafe { ahb::AHardwareBuffer_recvHandleFromUnixSocket(sv[1], &mut out) };
            println!("recv handle {i}: {r} ({:?})", out);
        }
    }
}

#[cfg(not(target_os = "android"))]
fn main() {}
