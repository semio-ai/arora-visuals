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

/// A primitive whose `COLOR_0` is zero on every vertex.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZeroColours {
    pub mesh: usize,
    pub primitive: usize,
    /// The mesh's name, where it has one.
    pub mesh_name: Option<String>,
}

/// Every primitive whose `COLOR_0` is zero on every vertex. The values are
/// read from the binary chunk; an attribute whose data lies elsewhere is
/// judged by its accessor's `min` and `max`, and left out when it has none.
pub(crate) fn find(json: &Value, bin: Option<&[u8]>) -> Vec<ZeroColours> {
    let Some(meshes) = json.get("meshes").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for (mesh, fields) in meshes.iter().enumerate() {
        let primitives = fields.get("primitives").and_then(Value::as_array);
        for (primitive, prim) in primitives.into_iter().flatten().enumerate() {
            let Some(accessor) = prim.pointer("/attributes/COLOR_0").and_then(Value::as_u64) else {
                continue;
            };
            if is_zero(json, bin, accessor).unwrap_or(false) {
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

/// Whether every value of `accessor` is zero; `None` when that cannot be
/// told.
fn is_zero(json: &Value, bin: Option<&[u8]>, accessor: u64) -> Option<bool> {
    let a = json
        .get("accessors")?
        .get(usize::try_from(accessor).ok()?)?;
    if let Some(answer) = read_zero(json, bin, a) {
        return Some(answer);
    }
    let min = a.get("min")?.as_array()?;
    let max = a.get("max")?.as_array()?;
    Some(min.iter().chain(max).all(|v| v.as_f64() == Some(0.0)))
}

/// Reads the accessor's data from the binary chunk: zero when every byte of
/// every element is. That covers float and normalized integer colours alike;
/// a float `-0.0` reads as non-zero, which only keeps an attribute.
fn read_zero(json: &Value, bin: Option<&[u8]>, a: &Value) -> Option<bool> {
    if a.get("sparse").is_some() {
        return None;
    }
    let view = json
        .get("bufferViews")?
        .get(usize::try_from(a.get("bufferView")?.as_u64()?).ok()?)?;
    if view.get("buffer").and_then(Value::as_u64).unwrap_or(0) != 0 {
        return None;
    }
    let bin = bin?;
    let component = match a.get("componentType")?.as_u64()? {
        5120 | 5121 => 1,
        5122 | 5123 => 2,
        5125 | 5126 => 4,
        _ => return None,
    };
    let components = match a.get("type")?.as_str()? {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        "VEC4" => 4,
        _ => return None,
    };
    let element = component * components;
    let count = usize::try_from(a.get("count")?.as_u64()?).ok()?;
    let stride = match view.get("byteStride").and_then(Value::as_u64) {
        Some(stride) => usize::try_from(stride).ok()?,
        None => element,
    };
    let start = usize::try_from(
        view.get("byteOffset").and_then(Value::as_u64).unwrap_or(0)
            + a.get("byteOffset").and_then(Value::as_u64).unwrap_or(0),
    )
    .ok()?;
    if count == 0 {
        return Some(true);
    }
    let end = start
        .checked_add(stride.checked_mul(count - 1)?)?
        .checked_add(element)?;
    let data = bin.get(start..end)?;
    Some((0..count).all(|i| {
        data[i * stride..i * stride + element]
            .iter()
            .all(|&b| b == 0)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc(min: Value, max: Value) -> Value {
        json!({
            "meshes": [{ "name": "shell", "primitives": [
                { "attributes": { "POSITION": 0, "COLOR_0": 1 } },
                { "attributes": { "POSITION": 0 } }
            ] }],
            "bufferViews": [{ "buffer": 0, "byteLength": 24 }],
            "accessors": [
                { "componentType": 5126, "type": "VEC3", "count": 2 },
                { "bufferView": 0, "componentType": 5126, "type": "VEC3", "count": 2, "min": min, "max": max }
            ]
        })
    }

    #[test]
    fn zeros_in_the_binary_chunk_are_found_and_dropped() {
        let mut json = doc(json!([0, 0, 0]), json!([0, 0, 0]));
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
        assert!(json
            .pointer("/meshes/0/primitives/0/attributes/POSITION")
            .is_some());
    }

    #[test]
    fn one_coloured_vertex_keeps_the_attribute_whatever_the_bounds_say() {
        let json = doc(json!([0, 0, 0]), json!([0, 0, 0]));
        let mut bin = [0u8; 24];
        bin[16..20].copy_from_slice(&0.5f32.to_le_bytes());
        assert!(find(&json, Some(&bin)).is_empty());
    }

    #[test]
    fn without_the_data_the_bounds_decide() {
        let zero = doc(json!([0, 0, 0]), json!([0, 0, 0]));
        assert_eq!(find(&zero, None).len(), 1);
        let grey = doc(json!([0.2, 0.2, 0.2]), json!([0.2, 0.2, 0.2]));
        assert!(find(&grey, None).is_empty());
    }

    #[test]
    fn a_stride_skips_the_bytes_between_elements() {
        let mut json = doc(json!([0, 0, 0]), json!([0, 0, 0]));
        json["bufferViews"][0]["byteStride"] = json!(16);
        json["bufferViews"][0]["byteLength"] = json!(28);
        let mut bin = [0u8; 28];
        // Bytes 12..16 lie between the two elements, outside either.
        bin[12] = 0xff;
        assert_eq!(find(&json, Some(&bin)).len(), 1);
    }
}
