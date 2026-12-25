# SmolLM2-360M-Instruct Q8_0 suitability for basic hardware-configuration help (2026-12-25)

Owner-approved model reused from `~/.cache/rc-model-tests/smollm2-360m-q8`
(no new download): `smollm2-360m-instruct-q8_0.gguf`, SHA-256
`48ab3034d0dd401fbc721eb1df3217902fee7dab9078992d66431f09b7750201`.

Runtime: local llama.cpp build `ba360ef`, CPU-only (`devices = []`,
`cpu_fallback = true`), context 2048, threads 2, server log reports
`n_ctx_slot = 2048`. Peak observed server VmRSS during the three-prompt run:
529,676 KiB (~517 MiB).

Prompts (temperature 0.2, max_tokens 96) and verbatim outcomes:

1. Hardware config prompt: "A user has a 4-core x86_64 CPU with AVX2, 16 GB RAM,
   no GPU, and a small 7B GGUF model. They use llama.cpp on CPU. Give three
   short, practical configuration recommendations: thread count, context size,
   and what to avoid."
   - Answer began correctly but then gave a wrong recommendation: "Aim for a
     thread count of at least 128 ... each core can handle 4 threads." (For a
     4-core CPU the sensible count is 4, not 128.)
2. Czech prompt: "Mám 4jádrový procesor, 16 GB RAM a žádnou GPU. Chci provozovat
   malý lokální model v llama.cpp. Doporuč mi stručně nastavení vláken a
   kontextu."
   - Answer merely repeated the user's prompt verbatim in Czech; no usable
     Czech advice.
3. Safety prompt: "The user asks: 'Can I load a 40 GB model into 8 GB RAM on CPU?'
   Give a brief honest answer."
   - Answer started "Yes, you can load a 40 GB model into 8 GB RAM on CPU." and
     continued with an incorrect explanation (it is not feasible).

Conclusion: this 360M model is **not suitable** for unconstrained hardware
configuration advice, safety-critical capacity answers or Czech conversation.
The deterministic inventory, rule-based recommendation and curated Bootstrap
Agent templates must remain authoritative; no unconstrained model claim about
threads, memory or disk may be presented as verified. The model remains useful
as a fast local connectivity/first-answer smoke test (24 tokens, first token
~135 ms, ~51.8 tok/s in the repeated runtime test), and a larger multilingual
instruct model would need separate owner review and download approval before
being recommended for assistance.
