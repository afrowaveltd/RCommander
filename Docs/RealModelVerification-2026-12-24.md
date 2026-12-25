# Real local inference verification — SmolLM2-360M-Instruct Q8_0 (2026-12-24)

Owner explicit consent: HuggingFaceTB/SmolLM2-360M-Instruct-GGUF,
`smollm2-360m-instruct-q8_0.gguf`, apache-2.0, declared 386 MB, SHA-256
`48ab3034d0dd401fbc721eb1df3217902fee7dab9078992d66431f09b7750201`.

## Setup

- Production HF metadata and file listing through the shared `EgressBroker`
  (`ensure_hub_grant`, `BrokerHubTransport`, `model_info` + `list_files`).
- Pinned to the commit returned by the Hub at verification time; license and
  digest checked before download; existing receipt/verification/publication path
  used.
- New trusted download origin added after the real redirect exposed it:
  `https://us.aws.cdn.hf.co` (HF's Xet CDN). Without it the broker correctly
  refused the CDN hop and the download ended as `WaitingForAuthorization`.
- Isolated test library/profile kept outside Git at
  `~/.cache/rc-model-tests/smollm2-360m-q8`; model file 369 MiB on disk
  (386 MB decimal), SHA-256 verified equal to the approved digest and Hub LFS
  metadata. Model files are not committed.

## Measured results (CPU, local llama.cpp build `ba360ef`)

- Runtime probe: version `1 (ba360ef)`, `devices = []`, `cpu_fallback = true`.
  Startup log contains `no usable GPU found ... compiled without GPU support`;
  no Vulkan device is available in this build, so **no GPU acceleration is
  claimed verified**. CPU fallback path is the only real backend measured.
- Model loaded with `context = 2048`, `threads = 2`, isolated log/profile.
  Server log: `n_ctx_slot = 2048`; loaded model consumed **VmRSS ≈ 514,180 KiB
  (~502 MiB)** while answering.
- First completion ("Say hello."): answer tokens **24**, prompt tokens **33**,
  first token **126 ms**, total **477 ms**, **~50.3 tokens/s**; streaming
  callbacks produced 108 characters.
- Cancellation: pre-cancelled control is refused/cancelled with no stuck
  request.
- Unload: process reaped, `/proc/<pid>` gone, loopback port no longer answers.
- Reload after unload: new process launched, healthy, answered 4 tokens, first
  token 124 ms, total 171 ms.
- Optional GPU test (`RC_REAL_GPU=1`) was not enabled; probe reported zero
  devices, so the honest result is CPU fallback.

## How to repeat

```
RC_ALLOW_MODEL_DOWNLOAD=1 \
RC_REAL_MODEL_REPO=HuggingFaceTB/SmolLM2-360M-Instruct-GGUF \
RC_REAL_MODEL_FILE=smollm2-360m-instruct-q8_0.gguf \
RC_REAL_MODEL_LICENSE=apache-2.0 \
RC_REAL_MODEL_SHA256=48ab3034d0dd401fbc721eb1df3217902fee7dab9078992d66431f09b7750201 \
RC_REAL_MODEL_DIR="$HOME/.cache/rc-model-tests/smollm2-360m-q8" \
cargo test -p rcommander --test real_model_opt_in -- --ignored --nocapture
```

The kept directory lets repeat runs reuse and re-verify the existing file
without downloading again. The default test suite remains offline.

## Not done in this pass

- Priority 2 runtime package installer/helper, sharded GGUF and real chat routing
  to the Bootstrap Agent profile are still open; the desktop backend fix found
  during this run (`list_files` for real Hub sizes/LFS digests) is included.
- No Vulkan-capable llama.cpp build exists on this host, so GPU inference was
  not run.
