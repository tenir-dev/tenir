# Checkpoints

What the tests of `src/model/` read. No weight is here.

## Real checkpoints

Their files, as Hugging Face served them on 2026-12-22, without a token. Each file is under its checkpoint's licence.

| Folder | Checkpoint | Licence | Commit |
| --- | --- | --- | --- |
| `qwen3.6-27b-fp8` | `Qwen/Qwen3.6-27B-FP8` | Apache-2.0 | `a56219b8202864dc6d3e565be5ff1eea01f54cb4` |
| `qwen3.5-4b` | `Qwen/Qwen3.5-4B` | Apache-2.0 | `851bf6e806efd8d0a36b00ddf55e13ccb7b8cd0a` |
| `qwen2.5-7b-instruct` | `Qwen/Qwen2.5-7B-Instruct` | Apache-2.0 | `a09a35458c702b33eeacc393d103063234e8bc28` |
| `smollm2-135m-instruct` | `HuggingFaceTB/SmolLM2-135M-Instruct` | Apache-2.0 | `12fd25f77366fa6b3b4b768ec3050bf629380bac` |
| `open-llama-3b` | `openlm-research/open_llama_3b`, whose weights are pickled only | Apache-2.0 | `141067009124b9c0aea62c76b3eb952174864057` |
| `qwen3-next-80b-a3b-instruct` | `Qwen/Qwen3-Next-80B-A3B-Instruct` | Apache-2.0 | `9c7f2fbe84465e40164a94cc16cd30b6999b0cc7` |
| `gemma-4-31b-it` | `google/gemma-4-31B-it` | Apache-2.0 | `842da3794eaa0b77d5f08bae87a17459d91ff475` |
| `falcon-40b` | `tiiuae/falcon-40b`, its `config.json` only | Apache-2.0 | `05ab2ee8d6b593bdbab17d728de5c028a7a94d83` |
| `mamba-codestral-7b` | `mistralai/Mamba-Codestral-7B-v0.1`, its `config.json` only | Apache-2.0 | `4f086c08c1e0f07bdc50ca25125dbbf7475d21da` |
| `whisper-large-v3` | `openai/whisper-large-v3`, its `config.json` only | Apache-2.0 | `06f233fe06e710322aca913c1bc4249a0d71fce1` |

- `config.json` is whole.
- `files.json` is the hub's list of the commit's files, whole, one file on each line.
- `model.safetensors.index.json` is trimmed: its `weight_map` keeps the first tensor of each file. Its `metadata` is whole, and in the 27B's it is empty.
- `model.safetensors.header` is the first 30,536 bytes of `model.safetensors`: the header's length and the header, and no tensor.

## Files of our own

We wrote these three, under this repository's licence. Each has only the settings that a test needs, and describes no checkpoint in full.

| Folder | What it shows |
| --- | --- |
| `window-pattern` | Layers that keep only the last tokens, told by a pattern and not by a list |
| `compressed-cache` | A cache that keeps one compressed value for each token |
| `no-cache-heads` | A model that names neither its KV heads nor its longest length |
