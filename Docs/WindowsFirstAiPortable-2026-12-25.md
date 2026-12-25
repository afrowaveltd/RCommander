# Windows x64 first AI test build

Use the **Windows first AI portable** workflow artifact for testing. The
workflow can also be started manually. It has read-only repository permissions
and publishes no release. It does not change ordinary developer builds.

## Build inputs and trust

The two official [llama.cpp b13710](https://github.com/ggml-org/llama.cpp/releases/tag/b13710)
archives are pinned by SHA-256 in `scripts/prepare-windows-ai.py`. The release
tag resolved to `5090ef2882aa8c665218b633b840ef48afd186c0` on 2026-12-25.
The job checks both pins before using the respective archive. It retains
the MIT license from that revision and shipped notices, builds package
manifests for the CPU and Vulkan server and DLLs, then compiles their
catalog into this test build. The default tracked catalogue remains unchanged.
A user-selected folder cannot add a trust entry. No weights or user profiles
are included. A file digest identifies content and does not sign the ZIP.

For updates, review the upstream release, tag revision, asset names, licenses
and hashes together before changing the pinned inputs. Do not fetch a new
digest automatically when a pinned archive fails verification.

## Clean PC acceptance

1. Download the Actions artifact and extract the inner ZIP completely.
   Keep the runtimes directory next to rcommander.exe. This build is unsigned.
2. Start RC as a regular user. Open Model Library, Hugging Face, First AI
   Setup. Inspect the machine. Check that the offered runtime has the
   expected revision and backend before approving the installation.
3. For an explicit CPU choice open the local package picker at
   `runtimes/llama.cpp/b13710-cpu-windows-x86_64`. A Vulkan build can be
   installed even when its GPU backend is unusable on the host. Check the
   device probe and a real completion before reporting acceleration.
4. Review the proposed model. In the proposal storage row use Browse to
   select an existing RC library or a folder for a new one. The selected
   directory itself becomes the library. Leave the automatic volume policy
   selected to retain the previous behaviour. Cancelling the folder dialog
   keeps the proposal intact. Changing the folder requires fresh approval.
5. On a shared drive, confirm the intended folder and that an existing
   descriptor is reused. Review model size, license and download before
   proceeding. Try a short conversation, quit, reopen and check history,
   local binding and runtime. Do not attach private tokens to test reports.

Keep evidence of the exact build, installation, GPU detection and completion
separate. A successful CPU version probe alone verifies none of the other steps.

## Test snapshot

[Actions artifact 17860926596](https://github.com/afrowaveltd/RCommander/actions/runs/51812982012/artifacts/17860926596)
was built from `7f2a868` without the separate browser PR. The inner
`RCommander-Windows-x64.zip` is 65,902,444 bytes. SHA-256:
`828f975f2cc6c74428bd60859de2fca9009f21571c4b5b1a8538bbcae2289d8b`.
The Actions wrapper has a separate checksum and retention period.
