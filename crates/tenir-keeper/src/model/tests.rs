// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Checkpoints read from memory: `tests/fixtures/models/README.md` says where
//! each file is from and which are trimmed.

use std::path::PathBuf;

use super::in_memory::InMemory;
use super::*;

mod declared;

const GIB: u64 = 1 << 30;

/// A fixture as its hub serves it: every file is listed, and only those
/// that the fixture holds can be read. It holds no large file: a file of
/// weights starts with a header of one tensor of 16 bits, with a name that the
/// index gives, and the file about its tokens is empty.
fn fixture(folder: &str, name: &str, commit: &str) -> InMemory {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models")
        .join(folder);
    let list = std::fs::read_to_string(root.join("files.json")).unwrap();
    let index = std::fs::read(root.join("model.safetensors.index.json")).unwrap_or_default();
    let index: serde_json::Value = serde_json::from_slice(&index).unwrap_or_default();
    let tensor = |file: &str| {
        let map = index["weight_map"].as_object()?;
        map.iter().find(|(_, f)| *f == file).map(|(name, _)| name)
    };
    let mut source = InMemory::new(name, commit);
    for mut file in hub::listed(&list) {
        let mut held = [file.path.clone(), format!("{}.header", file.path)]
            .iter()
            .find_map(|held| std::fs::read(root.join(held)).ok())
            .unwrap_or_default();
        if file.path == "tokenizer_config.json" {
            held = b"{}".into();
        }
        // A trimmed file is as large as what is left of it.
        if file.path.ends_with(".json") && !held.is_empty() {
            file.size = held.len() as u64;
        }
        if file.path.ends_with(".safetensors") && held.is_empty() {
            let name = tensor(&file.path).map_or("w", String::as_str);
            held = header(name, "BF16", file.size - HEADER);
        }
        source = source.with(file, &held);
    }
    source
}

/// The bytes before the tensors in a file that starts with [`header`].
const HEADER: u64 = 8 + 200;

/// The start of a safetensors file of one tensor.
fn header(name: &str, dtype: &str, bytes: u64) -> Vec<u8> {
    let json = format!(r#"{{"{name}":{{"dtype":"{dtype}","data_offsets":[0,{bytes}]}}}}"#);
    let mut header = (HEADER - 8).to_le_bytes().to_vec();
    header.extend(format!("{json:200}").bytes());
    header
}

/// A whole safetensors file, with one tensor of a byte.
fn tiny() -> Vec<u8> {
    let mut file = header("w", "I8", 1);
    file.push(0);
    file
}

/// The `config.json` of a model that has no more here.
fn config_of(folder: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models")
        .join(folder)
        .join("config.json");
    std::fs::read_to_string(path).unwrap()
}

fn qwen_27b() -> InMemory {
    fixture(
        "qwen3.6-27b-fp8",
        "Qwen/Qwen3.6-27B-FP8",
        "a56219b8202864dc6d3e565be5ff1eea01f54cb4",
    )
}

fn smollm() -> InMemory {
    fixture(
        "smollm2-135m-instruct",
        "HuggingFaceTB/SmolLM2-135M-Instruct",
        "12fd25f77366fa6b3b4b768ec3050bf629380bac",
    )
}

fn node(gpus: u32, gib: u64) -> Node {
    Node {
        gpu_bytes: gib * GIB,
        gpus,
    }
}

fn traffic(prompt_tokens: u64, answer_tokens: u64) -> Traffic {
    Traffic {
        prompt_tokens,
        answer_tokens,
    }
}

fn file(path: &str, size: u64) -> File {
    File {
        path: path.into(),
        size,
        hash: "git:00".into(),
    }
}

/// A checkpoint of one plain model, `x/y`, with these other files.
fn with_config(config: &str, others: &[(&str, &[u8])]) -> InMemory {
    let mut source = InMemory::new("x/y", "c0")
        .with(file("config.json", config.len() as u64), config.as_bytes());
    for (path, content) in others {
        source = source.with(file(path, content.len() as u64), content);
    }
    source
}

const LLAMA: &str = r#"{"architectures":["LlamaForCausalLM"],"num_hidden_layers":4,
    "num_attention_heads":8,"hidden_size":512,"max_position_embeddings":4096}"#;

async fn refused(source: &InMemory) -> Refusal {
    read(source, "main").await.unwrap_err()
}

/// Layers that keep every token.
fn every(layers: u32, heads: u32, head_bytes: u64) -> Vec<Kept> {
    vec![Kept {
        layers,
        heads,
        head_bytes,
        last: None,
    }]
}

#[tokio::test]
async fn a_hybrid_model_counts_only_the_layers_that_keep_tokens() {
    let c = read(&qwen_27b(), "main").await.unwrap();
    assert_eq!(c.commit, "a56219b8202864dc6d3e565be5ff1eea01f54cb4");
    assert_eq!(c.architecture, "Qwen3_5ForConditionalGeneration");
    assert_eq!((c.files.len(), c.weight_files.len()), (80, 66));
    assert!(c.only_safetensors);
    assert_eq!((c.kv_heads, c.head_dim), (4, 256));
    assert_eq!((c.longest_context, c.mtp_layers), (262_144, 1));
    assert_eq!(c.quantization.as_deref(), Some("fp8"));
    assert_eq!(
        c.layer_types[..4],
        [
            "linear_attention",
            "linear_attention",
            "linear_attention",
            "full_attention"
        ]
    );
    assert_eq!((c.kv.of_layers, c.kv.state), (64, true));
    assert_eq!(c.kv.of_type, Some(CacheType::Bits16));
    assert_eq!(c.kv.most, every(16, 4, 1024));
    assert_eq!(c.kv.most[0].bytes_per_token(1), 64 * 1024);
    // Its index gives no size, so this is the size of its 66 files.
    assert_eq!(c.weights_bytes, 30_866_866_928);
    // One of them holds only layers that a server may leave out.
    assert_eq!(
        c.weights_bytes - c.least_weights_bytes,
        477_202_224 - HEADER
    );
}

#[tokio::test]
async fn the_27b_fits_one_gpu_of_80_gib_as_far_as_its_files_say() {
    let c = read(&qwen_27b(), "main").await.unwrap();
    let fit = fit(&c, node(8, 80), traffic(130_000, 1_000)).unwrap();
    assert_eq!((fit.gpus, fit.max_model_len), (1, 131_072));
    // 92 of its 100 parts, less 4 GiB to work in and the weights.
    assert_eq!(
        fit.cache_bytes,
        80 * GIB * 92 / 100 - 4 * GIB - 30_866_866_928
    );
    // The state of its other layers takes some of it, and nothing here says
    // how much.
    assert_eq!((fit.cache_tokens, fit.known), (None, false));

    // On 44 GiB it is so near that the state decides.
    let near = super::fit(&c, node(1, 44), traffic(124_952, 1_000)).unwrap();
    assert_eq!((near.max_model_len, near.known), (125_952, false));
    assert_eq!(near.cache_tokens, None);
}

#[tokio::test]
async fn a_smaller_gpu_takes_the_fewest_that_hold_it() {
    let c = read(&qwen_27b(), "main").await.unwrap();
    let gpus = |node| fit(&c, node, traffic(130_000, 1_000)).map(|f| f.gpus);
    assert_eq!(gpus(node(8, 32)), Ok(2));
    // Two of these would hold it, were a server to fill them to the last byte.
    assert_eq!(gpus(node(8, 24)), Ok(4));
    assert_eq!(gpus(node(8, 16)), Ok(4));
    // It has four KV heads, and eight GPUs keep each of them twice.
    assert_eq!(gpus(node(8, 11)), Ok(8));
    // Three GPUs are used as two.
    assert_eq!(gpus(node(3, 32)), Ok(2));
    assert!(gpus(node(3, 16)).is_err());
}

#[tokio::test]
async fn the_4b_takes_its_size_from_its_index() {
    let source = fixture(
        "qwen3.5-4b",
        "Qwen/Qwen3.5-4B",
        "851bf6e806efd8d0a36b00ddf55e13ccb7b8cd0a",
    );
    let c = read(&source, "main").await.unwrap();
    assert_eq!(c.weights_bytes, 9_319_737_856);
    assert_eq!((c.kv.of_layers, c.kv.most), (32, every(8, 4, 1024)));
    assert_eq!(c.quantization, None);
}

#[tokio::test]
async fn a_dense_model_counts_every_layer() {
    let source = fixture(
        "qwen2.5-7b-instruct",
        "Qwen/Qwen2.5-7B-Instruct",
        "a09a35458c702b33eeacc393d103063234e8bc28",
    );
    let c = read(&source, "main").await.unwrap();
    assert_eq!(c.weights_bytes, 15_231_233_024);
    assert_eq!((c.kv_heads, c.head_dim), (4, 128));
    // It has a window's size and does not use it.
    assert_eq!((c.kv.of_layers, &c.kv.unsure), (28, &None));
    assert_eq!(c.kv.most, every(28, 4, 512));
}

#[tokio::test]
async fn a_single_file_gives_its_size_in_its_header() {
    let c = read(&smollm(), "main").await.unwrap();
    assert_eq!(c.weight_files, ["model.safetensors"]);
    assert_eq!(c.weights_bytes, 269_030_016);
    assert_eq!((c.heads, c.kv_heads, c.head_dim), (9, 3, 64));
    assert_eq!(c.kv.most, every(30, 3, 256));
    // Its nine heads cannot be split in two. Only the memory to work in, an
    // estimate, is too much for one GPU.
    let near = fit(&c, node(8, 4), traffic(1_000, 1_000)).unwrap();
    assert_eq!((near.gpus, near.known, near.cache_bytes), (1, false, 0));
    assert!(fit(&c, node(8, 5), traffic(1_000, 1_000)).unwrap().known);
}

#[tokio::test]
async fn the_longest_length_is_rounded_up_and_never_past_the_models_own() {
    let source = with_config(LLAMA, &[("a.safetensors", &tiny())]);
    let c = read(&source, "main").await.unwrap();
    assert_eq!(c.weights_bytes, 1);
    let len =
        |prompt, answer| fit(&c, node(1, 80), traffic(prompt, answer)).map(|f| f.max_model_len);
    assert_eq!(len(1_000, 24), Ok(1_024));
    assert_eq!(len(1_000, 25), Ok(2_048));
    assert_eq!(len(4_000, 96), Ok(4_096));
    assert_eq!(
        len(4_000, 97).unwrap_err().to_string(),
        "the longest prompt of 4,000 tokens and its answer of 97 are more than the 4,096 tokens that `x/y` can read; declare a shorter prompt or answer, or choose a model that reads more"
    );
    assert!(len(u64::MAX, 1).is_err());

    let odd = LLAMA.replace("4096", "3000");
    let source = with_config(&odd, &[("a.safetensors", &tiny())]);
    let c = read(&source, "main").await.unwrap();
    let len = |prompt| fit(&c, node(1, 80), traffic(prompt, 0)).map(|f| f.max_model_len);
    assert_eq!(len(2_900), Ok(3_000));
}

#[tokio::test]
async fn a_model_that_does_not_fit_says_so_with_its_numbers() {
    let c = read(&qwen_27b(), "main").await.unwrap();
    let said = |node| {
        fit(&c, node, traffic(100_000, 2_000))
            .unwrap_err()
            .to_string()
    };
    assert_eq!(
        said(node(1, 24)),
        "`Qwen/Qwen3.6-27B-FP8` needs about 38.6 GiB of GPU memory or more, an estimate, to serve requests of 102,400 tokens, and the GPUs that it can use on one node give it 22.0 GiB. Choose a smaller or more compressed version of the model, or ask ops for GPUs with more memory or for more of them on one node."
    );
    // Its weights fit here, so a shorter request would help.
    assert!(said(node(1, 32)).ends_with(" give it 29.4 GiB. Choose a smaller or more compressed version of the model, declare a shorter prompt or answer, or ask ops for GPUs with more memory or for more of them on one node."));
    // It can use four of these six GPUs.
    assert!(said(node(6, 8)).contains(" on one node give it 29.4 GiB. "));
    assert_eq!(
        said(node(0, 80)),
        "`Qwen/Qwen3.6-27B-FP8` needs a GPU, and the node that Tenir may use here has none; ask ops for a node with GPUs"
    );
}

#[tokio::test]
async fn a_repository_that_is_not_there_may_be_private() {
    let gone = InMemory::new("x/y", "c0").failing(SourceError::NoRepository);
    assert_eq!(
        refused(&gone).await.to_string(),
        "Hugging Face shows Tenir no model `x/y`: either it does not exist, or it is private and Tenir has no token to see it with; correct `model.source` in this pull request, or, if it is right and the model is private, ask ops to give Tenir a token that can read it, in the Secret that the charter names as `checkpoints.readSecret`"
    );
    assert_eq!(
        refused(&gone.with_credential()).await.to_string(),
        "Hugging Face shows Tenir no model `x/y`: either it does not exist, or it is private and Tenir's token cannot see it; correct `model.source` in this pull request, or, if it is right and the model is private, ask ops to give Tenir the token of an account that can"
    );
}

#[tokio::test]
async fn a_revision_that_is_not_there_is_named() {
    let e = read(&qwen_27b(), "v2`").await.unwrap_err();
    assert_eq!(
        e.to_string(),
        "`Qwen/Qwen3.6-27B-FP8` has no revision `v2'` on Hugging Face; use a branch, a tag or a full commit from the model's page"
    );
}

#[tokio::test]
async fn a_gated_repository_asks_for_a_token_or_for_access() {
    let gated = smollm().failing_reads(SourceError::Gated);
    assert_eq!(
        refused(&gated).await.to_string(),
        "`HuggingFaceTB/SmolLM2-135M-Instruct` is open only to accounts that were given access, and Tenir has no Hugging Face token; ask for access on the model's page, then ask ops to put a token of that account in a Secret and name it in the charter as `checkpoints.readSecret`"
    );
    assert_eq!(
        refused(&gated.with_credential()).await.to_string(),
        "`HuggingFaceTB/SmolLM2-135M-Instruct` is open only to accounts that were given access, and the account of Tenir's Hugging Face token is not one of them; ask for access on the model's page with that account, or ask ops to give Tenir a token of an account that has it"
    );
    let stale = smollm().failing(SourceError::CredentialRefused);
    assert_eq!(
        refused(&stale).await.to_string(),
        "Hugging Face does not accept the token that Tenir reads `HuggingFaceTB/SmolLM2-135M-Instruct` with, which may have expired; ask ops to give Tenir a new one"
    );
}

#[tokio::test]
async fn pickled_weights_are_refused() {
    let source = fixture(
        "open-llama-3b",
        "openlm-research/open_llama_3b",
        "141067009124b9c0aea62c76b3eb952174864057",
    );
    assert_eq!(
        refused(&source).await.to_string(),
        "`openlm-research/open_llama_3b` has its weights in `pytorch_model.bin`, and Tenir serves only weights in safetensors files, which cannot hold code; choose a version of the model that has `.safetensors` files, or convert it to one"
    );
    let none = with_config(LLAMA, &[("onnx/model.safetensors", b".")]);
    assert_eq!(
        refused(&none).await,
        Refusal::NotSafetensors {
            model: "x/y".into(),
            found: vec![]
        }
    );
    let index = br#"{"weight_map":{"a":"1.safetensors","b":"2.bin","c":"3.bin"}}"#;
    let mixed = with_config(LLAMA, &[("model.safetensors.index.json", index)]);
    let said = refused(&mixed).await.to_string();
    assert!(
        said.contains(" has its weights in `2.bin` and 1 more file, "),
        "{said}"
    );
}

/// A copy in another format beside the safetensors is never fetched, and is
/// no reason to refuse.
#[tokio::test]
async fn a_pickled_copy_beside_safetensors_is_left_alone() {
    let source = with_config(
        LLAMA,
        &[
            ("a.safetensors", &tiny()),
            ("b.safetensors", &tiny()),
            ("pytorch_model.bin", b"."),
        ],
    );
    let c = read(&source, "main").await.unwrap();
    assert!(!c.only_safetensors);
    assert_eq!(c.weight_files, ["a.safetensors", "b.safetensors"]);

    // A trainer's own settings are no weights.
    let trained = [
        ("a.safetensors", tiny()),
        ("training_args.bin", b".".to_vec()),
    ];
    let trained = trained.each_ref().map(|(path, held)| (*path, &held[..]));
    let c = read(&with_config(LLAMA, &trained), "main").await.unwrap();
    assert!(c.only_safetensors);
}

/// Mistral puts the same weights in a repository twice.
#[tokio::test]
async fn a_second_copy_of_the_weights_is_not_counted() {
    let tiny = tiny();
    let copy: (&str, &[u8]) = ("consolidated.safetensors", &tiny);
    let both = with_config(LLAMA, &[("model.safetensors", &tiny), copy]);
    let c = read(&both, "main").await.unwrap();
    assert_eq!(c.weight_files, ["model.safetensors"]);
    let c = read(&with_config(LLAMA, &[copy]), "main").await.unwrap();
    assert_eq!(c.weight_files, ["consolidated.safetensors"]);
}

#[tokio::test]
async fn a_model_that_needs_its_own_code_is_refused() {
    let config = LLAMA
        .replace("LlamaForCausalLM", "OwnForCausalLM")
        .replacen('{', r#"{"auto_map":{"AutoModel":"modeling.X"},"#, 1);
    let source = with_config(&config, &[("a.safetensors", b".")]);
    assert_eq!(
        refused(&source).await.to_string(),
        "`x/y` loads only with Python code from its own repository, for its architecture `OwnForCausalLM`, and Tenir runs no code that comes with a model; choose a model that loads without it"
    );
    // Its architecture is known here, and its type is not.
    let config = LLAMA.replacen(
        '{',
        r#"{"model_type":"own","auto_map":{"AutoConfig":"configuration.X"},"#,
        1,
    );
    let source = with_config(&config, &[("a.safetensors", b".")]);
    let said = refused(&source).await.to_string();
    assert!(said.contains(", for its model type `own`, and "), "{said}");
    let config = config.replace(r#""model_type":"own","#, "");
    let source = with_config(&config, &[("a.safetensors", b".")]);
    let said = refused(&source).await.to_string();
    assert!(said.contains(", to read its configuration, and "), "{said}");
    // The model loads, and its tokenizer does not.
    let tokenizer = br#"{"auto_map":{"AutoTokenizer":["tokenization.X",null]}}"#;
    let source = with_config(
        LLAMA,
        &[
            ("a.safetensors", b"."),
            ("tokenizer_config.json", tokenizer),
        ],
    );
    let said = refused(&source).await.to_string();
    assert!(said.contains(", to turn text into tokens, and "), "{said}");
}

#[tokio::test]
async fn a_hub_without_an_answer_is_nobodys_mistake() {
    let silent = smollm().failing(SourceError::NoAnswer("the hub answered 503".into()));
    let e = refused(&silent).await;
    assert!(e.can_pass());
    assert_eq!(
        e.to_string(),
        "Hugging Face gave no answer about `HuggingFaceTB/SmolLM2-135M-Instruct` that Tenir can use; nothing is wrong with what you declared, and it is worth asking again in a few minutes"
    );
    assert!(!refused(&with_config("{}", &[])).await.can_pass());
}

#[tokio::test]
async fn a_file_tenir_cannot_use_is_named() {
    let weights: (&str, &[u8]) = ("a.safetensors", b".");
    let lying: &[u8] = &[255, 0, 0, 0, 0, 0, 0, 0, b'{', b'}'];
    let empty: &[u8] = &[0; 10];
    let index = br#"{"weight_map":{"a":"a.safetensors","b":"gone.safetensors"}}"#;
    let large = InMemory::new("x/y", "c0")
        .with(file("config.json", 2 << 20), b"")
        .with(file("a.safetensors", 1), b".");
    for (source, says) in [
        (
            with_config("{", &[weights]),
            "Tenir cannot use `config.json` of `x/y`: it is not a JSON object, as a model's configuration is; check the file on the model's page, or choose another version of the model",
        ),
        (
            large,
            "Tenir cannot use `config.json` of `x/y`: it is larger than any Tenir reads; ",
        ),
        (
            InMemory::new("x/y", "c0").with(file("adapter_model.safetensors", 1), b"."),
            "Tenir cannot use `config.json` of `x/y`: it is not there, so this may be an addition to another model and not a whole one; ",
        ),
        (
            with_config(LLAMA, &[weights]),
            "Tenir cannot use `a.safetensors` of `x/y`: it is too short for a safetensors file; ",
        ),
        (
            with_config(LLAMA, &[("a.safetensors", lying)]),
            "Tenir cannot use `a.safetensors` of `x/y`: its header is longer than the file itself; ",
        ),
        (
            with_config(LLAMA, &[("a.safetensors", empty)]),
            "Tenir cannot use `a.safetensors` of `x/y`: its header is empty; ",
        ),
        (
            with_config(LLAMA, &[weights, ("model.safetensors.index.json", index)]),
            "Tenir cannot use `gone.safetensors` of `x/y`: the weights need it and it is not there; ",
        ),
    ] {
        let said = refused(&source).await.to_string();
        assert!(said.starts_with(says), "{said}");
    }
}

/// An index that says far less than its files hold was not written for them.
#[tokio::test]
async fn an_index_that_lies_about_the_size_is_not_believed() {
    let index =
        br#"{"metadata":{"total_size":1},"weight_map":{"a":"a.safetensors","b":"b.safetensors"}}"#;
    let source = with_config(LLAMA, &[("model.safetensors.index.json", index)])
        .with(
            file("a.safetensors", HEADER + 1000),
            &header("w", "F16", 1000),
        )
        .with(file("b.safetensors", HEADER + 10), b"");
    let c = read(&source, "main").await.unwrap();
    assert_eq!(c.weights_bytes, 2 * HEADER + 1010);
}

#[tokio::test]
async fn a_compressed_cache_is_not_counted_as_a_whole_one() {
    let source = fixture("compressed-cache", "x/y", "c0");
    let c = read(&source, "main").await.unwrap();
    assert_eq!(c.kv.most, every(47, 1, 1_152));
    let fit = fit(&c, node(1, 80), traffic(64_536, 1_000)).unwrap();
    assert_eq!((fit.max_model_len, fit.known), (65_536, true));
}

#[tokio::test]
async fn a_model_is_split_over_more_gpus_than_it_has_kv_heads() {
    let source = fixture(
        "qwen3-next-80b-a3b-instruct",
        "Qwen/Qwen3-Next-80B-A3B-Instruct",
        "9c7f2fbe84465e40164a94cc16cd30b6999b0cc7",
    );
    let c = read(&source, "main").await.unwrap();
    assert_eq!((c.heads, c.kv_heads), (16, 2));
    assert_eq!(c.weights_bytes, 162_649_725_440);
    // The last of its files holds only layers that a server may leave out.
    assert_eq!(
        c.weights_bytes - c.least_weights_bytes,
        3_301_131_296 - HEADER
    );
    assert_eq!(c.kv.most, every(12, 2, 1024));
    let gpus = |node| fit(&c, node, traffic(31_768, 1_000)).map(|f| f.gpus);
    assert_eq!(gpus(node(8, 80)), Ok(4));
    assert_eq!(gpus(node(8, 40)), Ok(8));
    assert!(gpus(node(2, 80)).is_err());
}

/// Its layers that keep only the last tokens still set memory aside for the
/// batches under way.
#[tokio::test]
async fn layers_with_a_window_need_more_than_the_window() {
    let source = fixture(
        "gemma-4-31b-it",
        "google/gemma-4-31B-it",
        "842da3794eaa0b77d5f08bae87a17459d91ff475",
    );
    let c = read(&source, "main").await.unwrap();
    assert_eq!(c.weights_bytes, 62_546_177_752);
    assert_eq!(c.kv.unsure, None);
    // 10 layers keep every token, in 4 heads of 512 of their own. The 50
    // others keep the last ones, in 16 heads of 256.
    let every = 10 * 4 * 2048 * 32_768;
    let last = 50 * 16 * 1024 * (1_023 + 2 * 8_192 + 1 + 16);
    assert_eq!(c.kv.most_bytes(32_768, 1), every + last);
    assert_eq!(c.kv.least_bytes(32_768, 1), every + last);
    let on = |gpus| fit(&c, node(gpus, 80), traffic(31_768, 1_000));
    assert!(matches!(on(1), Err(Refusal::DoesNotFit(_))));
    assert_eq!(on(2).map(|f| f.gpus), Ok(2));

    let source = fixture("window-pattern", "x/y", "c0");
    let c = read(&source, "main").await.unwrap();
    // Its file has a window and no list of layers: 1 in 6 keeps everything.
    let kept: Vec<_> = c.kv.most.iter().map(|k| (k.layers, k.last)).collect();
    assert_eq!(kept, [(10, None), (52, Some(1024))]);
    let fit = fit(&c, node(1, 80), traffic(130_072, 1_000)).unwrap();
    assert_eq!((fit.max_model_len, fit.known), (131_072, true));
}

/// Nothing is wrong with these files, and no sentence says so.
#[tokio::test]
async fn a_model_tenir_cannot_count_yet_is_not_blamed() {
    let memory = "Tenir cannot work out how much memory `x/y` needs yet; choose another model";
    let length = "the files of `x/y` do not say how long a text it can read, and Tenir does not serve a model without knowing it; choose another model";
    for (folder, says) in [
        ("falcon-40b", length),
        ("no-cache-heads", length),
        ("mamba-codestral-7b", memory),
        ("whisper-large-v3", memory),
    ] {
        let source = with_config(&config_of(folder), &[("a.safetensors", b".")]);
        assert_eq!(refused(&source).await.to_string(), says, "{folder}");
    }
}

/// Between the least and the most that the cache can take, only a run tells.
#[tokio::test]
async fn a_model_that_may_fit_is_not_refused() {
    let with = |setting: &str| {
        let config = LLAMA.replacen('{', &format!("{{{setting},"), 1);
        with_config(&config, &[]).with(
            file("model.safetensors", HEADER + 4 * GIB),
            &header("w", "BF16", 4 * GIB),
        )
    };
    // With a state of a size that nothing says, it is never known.
    let hybrid = read(&with(r#""mamba_d_state":16"#), "main").await.unwrap();
    let on = |gib| fit(&hybrid, node(1, gib), traffic(4_000, 0)).unwrap();
    assert!(!on(80).known && on(80).cache_tokens.is_none());

    let c = read(&with(r#""sliding_window":64"#), "main").await.unwrap();
    assert!(c.kv.unsure.is_some());
    let on = |gib| fit(&c, node(1, gib), traffic(4_000, 0));
    let sure = on(80).unwrap();
    assert!(sure.known && sure.cache_tokens.is_some());
    // 8.28 GiB can be filled, and the cache takes up to 32 MiB of the rest.
    assert!(on(9).unwrap().known);
    let mut c = c;
    c.weights_bytes = node(1, 9).usable(1) - inspect::WORKING_BYTES - (1 << 20);
    c.least_weights_bytes = c.weights_bytes;
    let perhaps = fit(&c, node(1, 9), traffic(4_000, 0)).unwrap();
    assert_eq!((perhaps.gpus, perhaps.max_model_len), (1, 4_096));
    assert_eq!((perhaps.known, perhaps.cache_tokens), (false, None));
    assert_eq!(perhaps.cache_bytes, 1 << 20);
    // Less to work in than Tenir estimates may do.
    let perhaps = fit(&c, node(1, 5), traffic(4_000, 0)).unwrap();
    assert_eq!((perhaps.known, perhaps.cache_bytes), (false, 0));
    // Its weights alone are too much here, however little the cache takes.
    let said = fit(&c, node(1, 4), traffic(4_000, 0)).unwrap_err();
    let said = said.to_string();
    assert!(
        said.starts_with("`x/y` needs about 8.4 GiB of GPU memory or more, an estimate, to"),
        "{said}"
    );
}

/// Layers for multi-token prediction stay on the disk when they are not used.
/// No model is refused for them, and none is known to fit without them.
#[tokio::test]
async fn weights_that_a_server_may_leave_out_refuse_no_model() {
    let index = br#"{"weight_map":{"model.layers.0.w":"1.safetensors","model.layers.4.w":"2.safetensors"}}"#;
    let with = |mtp: u32| {
        let config = LLAMA.replacen('{', &format!(r#"{{"num_nextn_predict_layers":{mtp},"#), 1);
        with_config(&config, &[("model.safetensors.index.json", index)])
            .with(
                file("1.safetensors", HEADER + 10 * GIB),
                &header("model.layers.0.w", "BF16", 10 * GIB),
            )
            .with(
                file("2.safetensors", HEADER + 6 * GIB),
                &header("model.layers.4.w", "BF16", 6 * GIB),
            )
    };
    let on = |c: &Checkpoint, gib| fit(c, node(1, gib), traffic(1_000, 0));
    let c = read(&with(1), "main").await.unwrap();
    assert_eq!(c.weights_bytes, 2 * HEADER + 16 * GIB);
    assert_eq!(c.least_weights_bytes, 2 * HEADER + 10 * GIB);
    assert!(on(&c, 24).unwrap().known);
    assert!(!on(&c, 16).unwrap().known);
    assert!(on(&c, 10).is_err());
    // A model without such layers has no fifth layer to leave out.
    let c = read(&with(0), "main").await.unwrap();
    assert_eq!(c.least_weights_bytes, c.weights_bytes);
    assert!(on(&c, 16).is_err());
}

/// The numbers of `nvidia/Llama-3.3-70B-Instruct-FP8`, which says so in a file
/// of its own. At 16 bits its cache would be too large.
#[tokio::test]
async fn a_cache_of_8_bits_is_counted_as_it_is_kept() {
    let config = r#"{"architectures":["LlamaForCausalLM"],"num_hidden_layers":80,
        "num_attention_heads":64,"num_key_value_heads":8,"head_dim":128,
        "max_position_embeddings":131072}"#;
    let quantized = br#"{"producer":{"name":"modelopt"},
        "quantization":{"quant_algo":"FP8","kv_cache_quant_algo":"FP8"}}"#;
    let with = |others: &[(&str, &[u8])]| {
        with_config(config, others).with(
            file("model.safetensors", HEADER + 72_656_376_832),
            &header("w", "I8", 72_656_376_832),
        )
    };
    let on_one = |c: &Checkpoint| fit(c, node(1, 80), traffic(7_000, 1_000)).unwrap();
    let file: (&str, &[u8]) = ("hf_quant_config.json", quantized);
    let c = read(&with(&[file]), "main").await.unwrap();
    assert_eq!(c.kv.of_type, Some(CacheType::Fp8));
    assert_eq!(c.quantization.as_deref(), Some("FP8"));
    assert_eq!(c.kv.most, every(80, 8, 256));
    let fit = on_one(&c);
    assert_eq!((fit.max_model_len, fit.known), (8_192, true));

    let c = read(&with(&[]), "main").await.unwrap();
    assert_eq!(c.kv.of_type, Some(CacheType::Bits16));
    assert!(!on_one(&c).known);

    let said = refused(&with(&[("hf_quant_config.json", b"[]")])).await;
    assert_eq!(
        said.to_string(),
        "Tenir cannot use `hf_quant_config.json` of `x/y`: it is not a JSON object; check the file on the model's page, or choose another version of the model"
    );
}

#[tokio::test]
async fn weights_of_32_bits_count_as_they_are_loaded() {
    let source = with_config(LLAMA, &[]).with(
        file("model.safetensors", HEADER + 100 * GIB),
        &header("w", "F32", 100 * GIB),
    );
    let c = read(&source, "main").await.unwrap();
    assert_eq!((c.weights_bytes, c.stored_bytes), (50 * GIB, 100 * GIB));
    assert_eq!(
        fit(&c, node(1, 80), traffic(1_000, 0)).map(|f| f.gpus),
        Ok(1)
    );
    // With an index, its largest file tells for all of them.
    let index = br#"{"weight_map":{"a":"1.safetensors","b":"2.safetensors"}}"#;
    let source = with_config(LLAMA, &[("model.safetensors.index.json", index)])
        .with(file("1.safetensors", 1_000), b"")
        .with(
            file("2.safetensors", HEADER + 3_000),
            &header("w", "F32", 3_000),
        );
    let c = read(&source, "main").await.unwrap();
    assert_eq!(c.stored_bytes, HEADER + 4_000);
    assert_eq!(c.weights_bytes, (HEADER + 4_000) / 2);
}

#[tokio::test]
async fn a_revision_that_no_repository_can_have_is_not_asked_for() {
    for revision in ["a b", "main\n", "\u{0}", "\u{a0}"] {
        let e = read(&smollm(), revision).await.unwrap_err();
        assert!(matches!(e, Refusal::NoRevision { .. }), "{revision:?}");
    }
}

#[tokio::test]
async fn a_repository_of_too_many_files_is_not_an_outage() {
    let e = refused(&smollm().failing(SourceError::TooManyFiles)).await;
    assert!(!e.can_pass());
    assert_eq!(
        e.to_string(),
        "`HuggingFaceTB/SmolLM2-135M-Instruct` has more than 20,000 files, which is more than Tenir reads of a model; choose a version of the model with fewer files"
    );
}

/// A source that never answers.
struct Silent;

impl Source for Silent {
    fn name(&self) -> &'static str {
        "x/y"
    }
    fn has_credential(&self) -> bool {
        false
    }
    async fn commit(&self, _: &str) -> Result<String, SourceError> {
        std::future::pending().await
    }
    async fn files(&self, _: &str) -> Result<Vec<File>, SourceError> {
        std::future::pending().await
    }
    async fn read(&self, _: &str, _: &File, _: u64) -> Result<Vec<u8>, SourceError> {
        std::future::pending().await
    }
    async fn range(&self, _: &str, _: &str, _: u64, _: u64) -> Result<Vec<u8>, SourceError> {
        std::future::pending().await
    }
}

#[tokio::test(start_paused = true)]
async fn reading_a_model_has_an_end() {
    let e = read(&Silent, "main").await.unwrap_err();
    assert!(e.can_pass());
    assert!(matches!(e, Refusal::NoAnswer { .. }));
}

/// The hub itself, without a token. Run it by name, with `--ignored`.
#[tokio::test]
#[ignore = "asks huggingface.co"]
async fn the_hub_answers_as_the_fixtures_say_live() {
    for source in [qwen_27b(), smollm()] {
        let kept = read(&source, "main").await.unwrap();
        let hub = Hub::new(&kept.model, None).unwrap();
        let live = read(&hub, &kept.commit).await.unwrap();
        assert_eq!(live.weights_bytes, kept.weights_bytes);
        assert_eq!(live.kv, kept.kv);
        assert_eq!(live.weight_files.len(), kept.weight_files.len());
    }
    let hub = Hub::new("nvidia/Llama-3.3-70B-Instruct-FP8", None).unwrap();
    let c = read(&hub, "main").await.unwrap();
    assert_eq!(c.kv.of_type, Some(CacheType::Fp8));
    let one = fit(&c, node(1, 80), traffic(7_000, 1_000)).unwrap();
    assert_eq!((one.gpus, one.known), (1, true));
    let refused = |name: &'static str, revision: &'static str| async move {
        read(&Hub::new(name, None).unwrap(), revision)
            .await
            .unwrap_err()
    };
    assert!(matches!(
        refused("Qwen/Qwen3.5-4B", "no-such-branch").await,
        Refusal::NoRevision { .. }
    ));
    assert!(matches!(
        refused("Qwen/no-such-model-of-theirs", "main").await,
        Refusal::NoRepository { .. }
    ));
    assert!(matches!(
        refused("meta-llama/Llama-3.1-8B-Instruct", "main").await,
        Refusal::Gated { .. }
    ));
}
