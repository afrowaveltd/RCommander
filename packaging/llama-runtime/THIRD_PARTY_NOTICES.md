# Third-party notices — llama.cpp runtime package

This package redistributes binaries built from llama.cpp and ggml.

## llama.cpp / ggml

- Project: llama.cpp (includes the ggml inference library and tools)
- Upstream: <https://github.com/ggml-org/llama.cpp>
- Licence: MIT
- Copyright: The ggml authors and llama.cpp contributors
- Full licence text: `LICENSE` in this directory.

The package is an independent redistribution. Its name and links do not imply
endorsement by the upstream project or its contributors.

## GPU backends

When a build includes Vulkan, CUDA, ROCm/HIP or Metal support, the
corresponding system/runtime libraries are used under their own licences and
are not bundled unless explicitly listed in `manifest.json`. The manifest names
the backend so the owner knows which driver/runtime is required.
