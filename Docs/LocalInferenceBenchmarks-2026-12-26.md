# Local inference measurements on the owner's workstation (2026-12-26)

Only measurements actually observed on this machine are recorded here.
Advertised upstream speeds are not measured performance. Configurations below
are not equivalent models or quantizations, so they are not a fair engine
ranking.

## Hardware profile

Collected through LocalMaxxer's documented `probe` IPC on this host (Windows 11):

| Item | Observed |
| --- | --- |
| CPU | AMD Ryzen 9 5950X 16-Core Processor, 16 physical / 32 logical, AVX2 |
| RAM | 127.9 GB installed, DDR4 2400, 110.3 GB available at probe time |
| GPU | AMD Radeon RX 6600, Vulkan 1.4.315, 7.73 GB VRAM (6.98 GB usable budget) |
| Driver | AMD proprietary driver 26.11.2, Vulkan; kernel path int8dot |
| OS | Windows 11 (owner workstation) |

## Real measurements

| Provider / engine | Model | Config | Load measurement | Generation measurement | Notes |
| --- | --- | --- | --- | --- | --- |
| Strata engine 0.1.94 HIP | `qwen3.8-flash-next-coder-iq1_m` (installed) | context 262,144, vision encoder loaded; direct `serve/server.py --engine strata --port 8080` | ~6 min from process start to `ready` (log markers reached 344 s) | Short non-streaming reply at ~5.3 tok/s (reasoning active, `max_tokens=32`; 60 prompt / 39 output tokens over two calls in the provider live test); with `reasoning_effort=none`, a 96-token streaming request returned 60 prompt / 39 output tokens; provider live test completed non-streaming + streaming in 7.29 s | `STRATA-OK` both modes; reasoning 119 chars in non-streaming; usage reported. Generation speed is approximate and not a benchmark suite result. No equivalent-quantization comparison. |
| LocalMaxxer `lmx-engine` 0.2.0 (Vulkan/int8dot) | `qwen4-35b-a3b` Q8_0 (49 GB, already installed) | default context 32,768, turbo default, plain text (no tools) | included in total | `LMX-OK`; 31 prompt / 4 answer tokens; whole test wall time 10.1 s including engine spawn, model load and shutdown | No temperature control via IPC; no per-token speed printed by the live check. Memory/VRAM peak not recorded. |
| Ollama | not measured this session | — | — | — | LocalMaxxer probe reported the system; no Ollama generation benchmark run here. |

## Gaps

- No equivalent-weights engine comparison (Strata model and LocalMaxxer model
  differ in size/quantization).
- No benchmark scenarios A–J, no peak VRAM/RAM capture, no TTFT/prefill
  separation for LocalMaxxer, no failure-rate or cancellation-latency dataset.
- No persistent performance database yet (Priority 6 remains).
