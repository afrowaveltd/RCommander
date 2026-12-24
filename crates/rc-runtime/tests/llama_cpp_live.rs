use rc_runtime::llama_cpp::probe_llama_cpp;
use std::path::PathBuf;
use std::time::Duration;

#[test]
fn live_probe_of_configured_llama_server() {
    let Some(program) = std::env::var_os("RC_LLAMA_SERVER") else {
        eprintln!("RC_LLAMA_SERVER not set; skipped live llama.cpp probe");
        return;
    };
    let program = PathBuf::from(program);
    let capabilities = probe_llama_cpp(&program, Duration::from_secs(10)).expect("probe");
    assert!(!capabilities.version.is_empty());
    assert!(capabilities.cpu_fallback);
    println!(
        "live llama.cpp version={} devices={:?}",
        capabilities.version, capabilities.devices
    );
    // CPU fallback must always be selectable even when devices exist.
    assert!(
        rc_runtime::llama_cpp::select_gpu(
            &capabilities,
            rc_runtime::llama_cpp::GpuSelection::CpuOnly
        )
        .unwrap()
        .is_none()
    );
}
