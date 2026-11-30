//! Diagnosis and the opt-in repairs over whole GLB files: what each option
//! rewrites, what it leaves for the other, and that a file is never changed
//! unasked.

use arora_import::{diagnose, repair, BrokenNode, RepairOptions, ZeroColours};
use serde_json::{json, Value};

/// A GLB holding `doc` as its JSON chunk and `bin` as its binary chunk.
fn glb(doc: &Value, bin: &[u8]) -> Vec<u8> {
    let mut text = serde_json::to_vec(doc).unwrap();
    text.resize(text.len().div_ceil(4) * 4, b' ');
    let mut bin = bin.to_vec();
    bin.resize(bin.len().div_ceil(4) * 4, 0);
    let total = 12 + 8 + text.len() + 8 + bin.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(text.len() as u32).to_le_bytes());
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&text);
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(b"BIN\0");
    out.extend_from_slice(&bin);
    out
}

fn json_chunk(bytes: &[u8]) -> Value {
    let len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    serde_json::from_slice(&bytes[20..20 + len]).unwrap()
}

/// A model with both defects: a null rotation on the node above a joint,
/// and a shell whose vertex colours are all zero (24 zero bytes).
fn both_defects() -> (Value, Vec<u8>) {
    let doc = json!({
        "asset": { "version": "2.0" },
        "nodes": [
            { "name": "head_mount", "rotation": [null, null, null, null], "children": [1] },
            { "name": "head", "mesh": 0, "extensions": { "RobotData": { "type": "fixed", "origin": {
                "translation": { "x": 0, "y": 0, "z": 0 },
                "rotation": { "r": 0.0, "p": null, "y": 1.0 } } } } }
        ],
        "meshes": [{ "name": "shell", "primitives": [{ "attributes": { "COLOR_0": 0 } }] }],
        "buffers": [{ "byteLength": 24 }],
        "bufferViews": [{ "buffer": 0, "byteLength": 24 }],
        "accessors": [{ "bufferView": 0, "componentType": 5126, "type": "VEC3", "count": 2 }]
    });
    (doc, vec![0u8; 24])
}

fn broken_head_mount() -> BrokenNode {
    BrokenNode {
        node: 0,
        rotation: true,
        translation: false,
        scale: false,
    }
}

fn zero_shell() -> ZeroColours {
    ZeroColours {
        mesh: 0,
        primitive: 0,
        mesh_name: Some("shell".into()),
    }
}

#[test]
fn diagnosis_finds_both_defects_and_changes_nothing() {
    let (doc, bin) = both_defects();
    let diagnosis = diagnose(&glb(&doc, &bin)).expect("the file parses");
    assert_eq!(diagnosis.node_transforms, vec![broken_head_mount()]);
    assert_eq!(diagnosis.zero_vertex_colours, vec![zero_shell()]);
    assert!(!diagnosis.is_clean());
}

#[test]
fn no_option_means_no_rewrite() {
    let (doc, bin) = both_defects();
    let repaired = repair(&glb(&doc, &bin), RepairOptions::default()).expect("the file parses");
    assert!(repaired.bytes.is_none());
    assert_eq!(repaired.diagnosis.node_transforms.len(), 1);
}

#[test]
fn the_node_option_rebuilds_the_rotation_and_leaves_the_colours() {
    let (doc, bin) = both_defects();
    let options = RepairOptions {
        node_transforms: true,
        ..Default::default()
    };
    let bytes = repair(&glb(&doc, &bin), options)
        .expect("the file parses")
        .bytes
        .expect("a chosen defect is rewritten");

    let out = json_chunk(&bytes);
    let q: Vec<f64> = out["nodes"][0]["rotation"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    let half: f64 = 0.5;
    for (a, b) in q.iter().zip([0.0, 0.0, half.sin(), half.cos()]) {
        assert!((a - b).abs() < 1e-12, "{q:?}");
    }
    assert_eq!(out["nodes"][1], doc["nodes"][1]);
    assert_eq!(out["meshes"], doc["meshes"]);

    // The binary chunk follows the rewritten JSON unchanged.
    assert!(bytes.ends_with(&bin));
    assert_eq!(
        u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize,
        bytes.len()
    );
    assert_eq!(
        diagnose(&bytes).unwrap().zero_vertex_colours,
        vec![zero_shell()]
    );
}

#[test]
fn the_colour_option_drops_the_attribute_and_leaves_the_nodes() {
    let (doc, bin) = both_defects();
    let options = RepairOptions {
        zero_vertex_colours: true,
        ..Default::default()
    };
    let bytes = repair(&glb(&doc, &bin), options)
        .expect("the file parses")
        .bytes
        .expect("a chosen defect is rewritten");
    let out = json_chunk(&bytes);
    assert_eq!(out["meshes"][0]["primitives"][0]["attributes"], json!({}));
    assert_eq!(out["nodes"], doc["nodes"]);
}

#[test]
fn a_clean_file_is_not_rewritten_whatever_is_asked() {
    let doc = json!({
        "asset": { "version": "2.0" },
        "nodes": [{ "rotation": [0.0, 0.0, 0.0, 1.0], "translation": [1.0, 2.0, 3.0] }]
    });
    let all = RepairOptions {
        node_transforms: true,
        zero_vertex_colours: true,
    };
    let repaired = repair(&glb(&doc, &[0; 4]), all).expect("the file parses");
    assert!(repaired.bytes.is_none());
    assert!(repaired.diagnosis.is_clean());
}

/// A GLB whose JSON chunk is `text` exactly, with an empty binary chunk.
fn glb_text(text: &str) -> Vec<u8> {
    let mut json = text.as_bytes().to_vec();
    json.resize(json.len().div_ceil(4) * 4, b' ');
    let total = 12 + 8 + json.len() + 8;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&json);
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(b"BIN\0");
    out
}

#[test]
fn a_repair_keeps_every_value_it_does_not_change_as_written() {
    // Past u64, so a float would round it; and a number written as text that
    // reads back differently from how a float would print it.
    let text = r#"{"asset":{"version":"2.0"},"extras":{"id":18446744073709551617,"exact":0.30000000000000004000},"nodes":[{"rotation":[null,null,null,null],"extras":{"seq":123456789012345678901234567890}}]}"#;
    let options = RepairOptions {
        node_transforms: true,
        ..Default::default()
    };
    let bytes = repair(&glb_text(text), options)
        .expect("the file parses")
        .bytes
        .expect("the broken rotation is rebuilt");
    let len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let out = std::str::from_utf8(&bytes[20..20 + len]).unwrap();
    assert!(out.contains("18446744073709551617"), "{out}");
    assert!(out.contains("0.30000000000000004000"), "{out}");
    assert!(out.contains("123456789012345678901234567890"), "{out}");
    assert!(!out.contains("null"), "{out}");
}

#[test]
fn a_malformed_sibling_survives_a_repair_of_its_neighbour() {
    let text = r#"{"asset":{"version":"2.0"},"nodes":[{"rotation":[null,null,null,null]},null,7],"meshes":[null,{"primitives":[null,{"attributes":{"COLOR_0":0}}]}],"accessors":[{"componentType":5126,"type":"VEC3","count":1}]}"#;
    let all = RepairOptions {
        node_transforms: true,
        zero_vertex_colours: true,
    };
    let repaired = repair(&glb_text(text), all).expect("the file parses");
    assert_eq!(repaired.diagnosis.node_transforms.len(), 1);
    assert_eq!(repaired.diagnosis.zero_vertex_colours.len(), 1);
    let bytes = repaired.bytes.expect("both defects are repaired");
    let len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let out: Value = serde_json::from_slice(&bytes[20..20 + len]).unwrap();
    assert_eq!(out["nodes"], json!([{}, null, 7]));
    assert_eq!(
        out["meshes"],
        json!([null, { "primitives": [null, { "attributes": {} }] }])
    );
}

#[test]
fn a_file_that_is_not_a_glb_is_an_error() {
    assert!(diagnose(b"not a glb").is_err());
}

/// Runs over real exported models when they are named, separated by `:`, e.g.
/// `ARORA_IMPORT_REPAIR_GLB=~/Downloads/Edelweiss.glb:~/Downloads/reachy-mini.glb cargo test -p arora-import`:
/// with every option, the result diagnoses clean.
#[test]
fn named_models_come_back_clean() {
    let Ok(paths) = std::env::var("ARORA_IMPORT_REPAIR_GLB") else {
        return;
    };
    let all = RepairOptions {
        node_transforms: true,
        zero_vertex_colours: true,
    };
    for path in paths.split(':').filter(|p| !p.is_empty()) {
        let bytes = std::fs::read(path).expect("the named model reads");
        let repaired = repair(&bytes, all).expect("the named model parses");
        let after = diagnose(repaired.bytes.as_deref().unwrap_or(&bytes)).unwrap();
        assert!(after.is_clean(), "{path}: {after:?}");
        eprintln!(
            "{path}: rebuilt {} nodes, dropped {} zero COLOR_0",
            repaired.diagnosis.node_transforms.len(),
            repaired.diagnosis.zero_vertex_colours.len()
        );
    }
}
