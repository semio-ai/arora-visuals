//! Finds and drops `COLOR_0` attributes that are zero on every vertex.
//!
//! glTF multiplies a primitive's `COLOR_0` into its base colour, so a
//! renderer that follows the specification draws such a primitive black.
//! three.js draws it in its material's colour unless the material sets
//! `vertexColors`, which Studio's scene never does, so models exported from
//! three.js carry the attribute unnoticed. An attribute of zeros carries no
//! colour, so dropping it changes nothing a model meant to show; a model with
//! real vertex colours has at least one non-zero vertex and is left alone.

use serde_json::Value;

use crate::gltf::Document;

/// A primitive whose `COLOR_0` is zero on every vertex.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZeroColours {
    pub mesh: usize,
    pub primitive: usize,
    /// The mesh's name, where it has one.
    pub mesh_name: Option<String>,
}

/// Every primitive whose `COLOR_0` is zero on every vertex, read as a
/// renderer reads it. An attribute whose values cannot be read here (its
/// data compressed, or outside the binary chunk, or malformed) is left out:
/// its accessor's `min` and `max` are never taken in place of its data,
/// since they can disagree with it. A Draco-compressed primitive is left out
/// whole: its accessors may name no bufferView, which reads as zeros, while
/// a renderer decodes them from the compressed buffer.
pub(crate) fn find(json: &Value, bin: Option<&[u8]>) -> Vec<ZeroColours> {
    let Some(meshes) = json.get("meshes").and_then(Value::as_array) else {
        return Vec::new();
    };
    let document = Document {
        json,
        bin: bin.unwrap_or(&[]),
    };
    let mut found = Vec::new();
    // An accessor shared by several primitives is read once.
    let mut zero: std::collections::HashMap<u64, bool> = Default::default();
    for (mesh, fields) in meshes.iter().enumerate() {
        let primitives = fields.get("primitives").and_then(Value::as_array);
        for (primitive, prim) in primitives.into_iter().flatten().enumerate() {
            if prim
                .pointer("/extensions/KHR_draco_mesh_compression")
                .is_some()
            {
                continue;
            }
            let Some(accessor) = prim.pointer("/attributes/COLOR_0").and_then(Value::as_u64) else {
                continue;
            };
            let is_zero = *zero
                .entry(accessor)
                .or_insert_with(|| document.is_zero(accessor) == Ok(true));
            if is_zero {
                found.push(ZeroColours {
                    mesh,
                    primitive,
                    mesh_name: fields
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                });
            }
        }
    }
    found
}

/// Drops the `COLOR_0` of each primitive [`find`] reported. The accessor
/// stays, unused, so no other index in the document moves.
pub(crate) fn drop(json: &mut Value, zero: &[ZeroColours]) {
    for found in zero {
        let path = format!(
            "/meshes/{}/primitives/{}/attributes",
            found.mesh, found.primitive
        );
        if let Some(attributes) = json.pointer_mut(&path).and_then(Value::as_object_mut) {
            attributes.remove("COLOR_0");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// One mesh, `shell`, whose first primitive's `COLOR_0` is accessor 0:
    /// two float `VEC3` colours in a 24-byte view of the binary chunk.
    fn doc() -> Value {
        json!({
            "meshes": [{ "name": "shell", "primitives": [
                { "attributes": { "COLOR_0": 0 } },
                { "attributes": {} }
            ] }],
            "buffers": [{ "byteLength": 24 }],
            "bufferViews": [{ "buffer": 0, "byteLength": 24 }],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "type": "VEC3", "count": 2 }
            ]
        })
    }

    fn floats(values: &[f32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    #[test]
    fn zeros_are_found_and_dropped() {
        let mut json = doc();
        let found = find(&json, Some(&[0u8; 24]));
        assert_eq!(
            found,
            vec![ZeroColours {
                mesh: 0,
                primitive: 0,
                mesh_name: Some("shell".into())
            }]
        );
        drop(&mut json, &found);
        assert!(json
            .pointer("/meshes/0/primitives/0/attributes/COLOR_0")
            .is_none());
    }

    #[test]
    fn one_coloured_vertex_keeps_the_attribute_whatever_the_bounds_say() {
        let mut json = doc();
        json["accessors"][0]["min"] = json!([0, 0, 0]);
        json["accessors"][0]["max"] = json!([0, 0, 0]);
        let bin = floats(&[0.0, 0.0, 0.0, 0.0, 0.5, 0.0]);
        assert!(find(&json, Some(&bin)).is_empty());
    }

    #[test]
    fn negative_zero_is_zero() {
        let bin = floats(&[-0.0, 0.0, 0.0, 0.0, -0.0, 0.0]);
        assert_eq!(find(&doc(), Some(&bin)).len(), 1);
    }

    #[test]
    fn data_that_cannot_be_read_is_kept_even_with_zero_bounds() {
        let mut compressed = doc();
        compressed["accessors"][0]["min"] = json!([0, 0, 0]);
        compressed["accessors"][0]["max"] = json!([0, 0, 0]);
        // The binary chunk holds a zero fallback; a renderer decodes the
        // compressed copy instead.
        compressed["bufferViews"][0]["extensions"] =
            json!({ "EXT_meshopt_compression": { "buffer": 0 } });
        assert!(find(&compressed, Some(&[0u8; 24])).is_empty());

        let mut elsewhere = doc();
        elsewhere["buffers"][0]["uri"] = json!("colours.bin");
        assert!(find(&elsewhere, Some(&[0u8; 24])).is_empty());

        assert!(find(&doc(), None).is_empty());
    }

    #[test]
    fn a_draco_compressed_primitive_is_left_alone() {
        // Its colours are decoded from the Draco buffer; the accessor names
        // no bufferView, which on its own would read as zeros.
        let mut json = doc();
        json["accessors"][0]
            .as_object_mut()
            .unwrap()
            .remove("bufferView");
        assert_eq!(find(&json, Some(&[0u8; 24])).len(), 1);
        json["meshes"][0]["primitives"][0]["extensions"] = json!({
            "KHR_draco_mesh_compression": { "bufferView": 0, "attributes": { "COLOR_0": 0 } }
        });
        assert!(find(&json, Some(&[0u8; 24])).is_empty());
    }

    #[test]
    fn a_stride_skips_the_bytes_between_elements() {
        let mut json = doc();
        json["bufferViews"][0]["byteStride"] = json!(16);
        json["bufferViews"][0]["byteLength"] = json!(28);
        let mut bin = [0u8; 28];
        // Bytes 12..16 lie between the two elements, outside either.
        bin[12] = 0xff;
        assert_eq!(find(&json, Some(&bin)).len(), 1);
    }

    #[test]
    fn a_sparse_substitution_is_applied() {
        // No bufferView, so zeros, with element 1 replaced: by zero, then by
        // red. Indices (one u8, padded) and values share the binary chunk.
        let sparse = |value: f32| {
            let mut json = doc();
            json["buffers"][0]["byteLength"] = json!(16);
            json["bufferViews"] = json!([
                { "buffer": 0, "byteLength": 4 },
                { "buffer": 0, "byteOffset": 4, "byteLength": 12 }
            ]);
            json["accessors"][0] = json!({
                "componentType": 5126, "type": "VEC3", "count": 3,
                "sparse": { "count": 1,
                    "indices": { "bufferView": 0, "componentType": 5121 },
                    "values": { "bufferView": 1 } }
            });
            let mut bin = vec![1u8, 0, 0, 0];
            bin.extend(floats(&[value, 0.0, 0.0]));
            (json, bin)
        };
        let (zero, bin) = sparse(0.0);
        assert_eq!(find(&zero, Some(&bin)).len(), 1);
        let (red, bin) = sparse(1.0);
        assert!(find(&red, Some(&bin)).is_empty());
    }

    #[test]
    fn a_corrupt_count_or_offset_is_rejected_not_scanned() {
        let mut huge = doc();
        huge["accessors"][0]["count"] = json!(u64::MAX);
        huge["bufferViews"][0]["byteStride"] = json!(0);
        assert!(find(&huge, Some(&[0u8; 24])).is_empty());

        let mut far = doc();
        far["bufferViews"][0]["byteOffset"] = json!(u64::MAX - 3);
        far["accessors"][0]["byteOffset"] = json!(4);
        assert!(find(&far, Some(&[0u8; 24])).is_empty());
    }
}
