# llama.cpp runtime package (RCommander)

This directory holds the licence and notice material that ships next to every
redistributed llama.cpp runtime package.

- Upstream project: <https://github.com/ggml-org/llama.cpp>
- Licence: MIT (`LICENSE`)
- Third-party notices: `THIRD_PARTY_NOTICES.md`

An actual package directory (not committed to this repository) contains the
platform binaries and libraries plus these notices, together with a
`manifest.json` produced/verified by `rc_runtime::llama_cpp`:

- pinned `runtime_version`, `target_os`, `target_arch`, `backend`
  (`cpu`, `vulkan`, `cuda`, `rocm`, `metal`),
- `executable` and every shipped file with exact size and SHA-256,
- `license_spdx` = `MIT`, `upstream_url`,
- required notice files (`LICENSE`, `THIRD_PARTY_NOTICES.md`).

`build_runtime_package` refuses unsafe relative paths, missing files, missing
or empty notices and missing licence metadata. `verify_runtime_package` checks
every digest, size and notice before a runtime is allowed to start. Absolute
paths are never written into the manifest.

The runtime is started only on loopback (`127.0.0.1`, ephemeral port) with the
verified GGUF referenced directly from the approved model library (`-m <file>`),
CPU fallback (`-ngl 0 --device none`) or a device listed by the binary
(`--list-devices`, including Vulkan/CUDA/ROCm/Metal).
