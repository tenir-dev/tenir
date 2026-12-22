# Checkpoints

What the tests of `src/model/` read: files of real checkpoints, as Hugging Face served them on 2026-12-22, without a token. No weight is here. Each checkpoint is under the Apache License, Version 2.0.

| Folder | Checkpoint | Commit |
| --- | --- | --- |
| `qwen3.6-27b-fp8` | `Qwen/Qwen3.6-27B-FP8` | `a56219b8202864dc6d3e565be5ff1eea01f54cb4` |
| `qwen3.5-4b` | `Qwen/Qwen3.5-4B` | `851bf6e806efd8d0a36b00ddf55e13ccb7b8cd0a` |
| `qwen2.5-7b-instruct` | `Qwen/Qwen2.5-7B-Instruct` | `a09a35458c702b33eeacc393d103063234e8bc28` |
| `smollm2-135m-instruct` | `HuggingFaceTB/SmolLM2-135M-Instruct` | `12fd25f77366fa6b3b4b768ec3050bf629380bac` |
| `open-llama-3b` | `openlm-research/open_llama_3b`, whose weights are pickled only | `141067009124b9c0aea62c76b3eb952174864057` |

- `config.json` is whole.
- `files.json` is the hub's list of the commit's files, whole, one file on each line.
- `model.safetensors.index.json` is trimmed: its `weight_map` keeps the first tensor of each file. Its `metadata` is whole, and in the 27B's it is empty.
- `model.safetensors.header` is the first 30,536 bytes of `model.safetensors`: the header's length and the header, and no tensor.
