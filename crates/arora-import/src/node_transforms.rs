//! Rebuilds node transforms that are not valid glTF.
//!
//! Some URDF exports write a joint origin's missing pitch or yaw as `null`,
//! and the node rotation built from it as `[null, null, null, null]`. glTF
//! requires numbers there. three.js copies the nulls into the quaternion and
//! its arithmetic takes them as zeros, so it draws the node unrotated, losing
//! the roll the origin does give; Bevy's glTF loader refuses the whole file.
//!
//! The exporter places each joint under a node that carries the joint's
//! origin, and records that origin in the joint node's `RobotData`. So a
//! broken rotation is rebuilt from that origin's roll, pitch and yaw, and a
//! broken translation from its translation, a missing component taken as 0.
//! A node with no joint beneath it to go by loses the broken field, which
//! leaves it at the glTF default (identity).

use serde_json::{Map, Value};

/// A node whose transform is not valid glTF, and which of its fields are not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokenNode {
    pub node: usize,
    pub rotation: bool,
    pub translation: bool,
    pub scale: bool,
}

/// Every node with a transform field that is not an array of finite
/// numbers, in index order.
pub(crate) fn find(json: &Value) -> Vec<BrokenNode> {
    let Some(nodes) = json.get("nodes").and_then(Value::as_array) else {
        return Vec::new();
    };
    nodes
        .iter()
        .enumerate()
        .filter_map(|(node, fields)| {
            let found = BrokenNode {
                node,
                rotation: is_broken(fields.get("rotation"), 4),
                translation: is_broken(fields.get("translation"), 3),
                scale: is_broken(fields.get("scale"), 3),
            };
            (found.rotation || found.translation || found.scale).then_some(found)
        })
        .collect()
}

/// Rebuilds the fields [`find`] reported.
pub(crate) fn rebuild(json: &mut Value, broken: &[BrokenNode]) {
    let Some(nodes) = json.get_mut("nodes").and_then(Value::as_array_mut) else {
        return;
    };
    for &BrokenNode {
        node: i,
        rotation,
        translation,
        scale,
    } in broken
    {
        let origin = joint_origin(nodes, i).cloned();
        let node = nodes[i]
            .as_object_mut()
            .expect("a node with fields is an object");
        if rotation {
            let rpy = origin.as_ref().and_then(|o| o.get("rotation"));
            let quat = quat_from_rpy(
                component(rpy, "r"),
                component(rpy, "p"),
                component(rpy, "y"),
            );
            set_or_remove(node, "rotation", &quat, &[0.0, 0.0, 0.0, 1.0]);
        }
        if translation {
            let xyz = origin.as_ref().and_then(|o| o.get("translation"));
            let t = [
                component(xyz, "x"),
                component(xyz, "y"),
                component(xyz, "z"),
            ];
            set_or_remove(node, "translation", &t, &[0.0, 0.0, 0.0]);
        }
        if scale {
            node.remove("scale");
        }
    }
}

/// A transform field is broken when it is present and not exactly its
/// components (four for a rotation, three for a translation or a scale), all
/// finite numbers. An absent field is the glTF default, not a defect.
fn is_broken(field: Option<&Value>, components: usize) -> bool {
    match field {
        None => false,
        Some(Value::Array(items)) => {
            items.len() != components
                || items
                    .iter()
                    .any(|v| !v.as_f64().is_some_and(f64::is_finite))
        }
        Some(_) => true,
    }
}

/// The origin of the first joint among the node's children: the joint this
/// node places, by the exporter's layout.
fn joint_origin(nodes: &[Value], node: usize) -> Option<&Value> {
    nodes[node]
        .get("children")?
        .as_array()?
        .iter()
        .filter_map(|c| nodes.get(usize::try_from(c.as_u64()?).ok()?))
        .find_map(|child| child.pointer("/extensions/RobotData/origin"))
}

fn component(of: Option<&Value>, key: &str) -> f64 {
    of.and_then(|o| o.get(key))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
}

/// URDF's `rpy`: fixed-axis rotations about X, then Y, then Z, so
/// `R = Rz(yaw)·Ry(pitch)·Rx(roll)`. Returned as glTF's `[x, y, z, w]`.
fn quat_from_rpy(roll: f64, pitch: f64, yaw: f64) -> [f64; 4] {
    let (sr, cr) = (roll / 2.0).sin_cos();
    let (sp, cp) = (pitch / 2.0).sin_cos();
    let (sy, cy) = (yaw / 2.0).sin_cos();
    [
        sr * cp * cy - cr * sp * sy,
        cr * sp * cy + sr * cp * sy,
        cr * cp * sy - sr * sp * cy,
        cr * cp * cy + sr * sp * sy,
    ]
}

/// Writes `value`, or drops the field when it equals the glTF default, so a
/// repaired node reads as one that was exported well.
fn set_or_remove(node: &mut Map<String, Value>, key: &str, value: &[f64], default: &[f64]) {
    if value
        .iter()
        .zip(default)
        .all(|(v, d)| (v - d).abs() < 1e-12)
    {
        node.remove(key);
    } else {
        node.insert(key.to_owned(), Value::from(value.to_vec()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn approx(a: &Value, b: [f64; 4]) {
        let a: Vec<f64> = a
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        for (x, y) in a.iter().zip(b) {
            assert!((x - y).abs() < 1e-9, "{a:?} != {b:?}");
        }
    }

    #[test]
    fn a_rotation_is_rebuilt_from_the_joint_origin_beneath_it() {
        let mut doc = json!({ "nodes": [
            { "rotation": [null, null, null, null], "translation": [0.1, 0.0, 0.05], "children": [1] },
            { "extensions": { "RobotData": { "type": "fixed", "origin": {
                "translation": { "x": 0.1, "y": 0, "z": 0.05 },
                "rotation": { "r": 1.0, "p": null, "y": null } } } } }
        ]});
        let broken = find(&doc);
        assert_eq!(
            broken,
            vec![BrokenNode {
                node: 0,
                rotation: true,
                translation: false,
                scale: false
            }]
        );
        rebuild(&mut doc, &broken);
        let half = 0.5_f64;
        approx(
            &doc["nodes"][0]["rotation"],
            [half.sin(), 0.0, 0.0, half.cos()],
        );
        assert_eq!(doc["nodes"][0]["translation"], json!([0.1, 0.0, 0.05]));
    }

    #[test]
    fn roll_pitch_yaw_compose_as_urdf_does() {
        // Rz(yaw)·Ry(pitch)·Rx(roll) applied to x̂: with pitch = yaw = π/2
        // and no roll, x̂ goes to −ẑ under Ry, which Rz leaves alone.
        let [x, y, z, w] = quat_from_rpy(
            0.0,
            std::f64::consts::FRAC_PI_2,
            std::f64::consts::FRAC_PI_2,
        );
        let v = [1.0, 0.0, 0.0];
        // v' = v + 2w(q×v) + 2q×(q×v)
        let q = [x, y, z];
        let cross = |a: [f64; 3], b: [f64; 3]| {
            [
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
            ]
        };
        let t = cross(q, v);
        let u = cross(q, t);
        let out: Vec<f64> = (0..3).map(|k| v[k] + 2.0 * w * t[k] + 2.0 * u[k]).collect();
        for (a, b) in out.iter().zip([0.0, 0.0, -1.0]) {
            assert!((a - b).abs() < 1e-9, "{out:?}");
        }
    }

    #[test]
    fn a_node_with_no_joint_to_go_by_falls_back_to_the_default() {
        let mut doc = json!({ "nodes": [
            { "rotation": [null, null, null, null], "scale": [1.0, null, 1.0] }
        ]});
        let broken = find(&doc);
        rebuild(&mut doc, &broken);
        assert_eq!(doc["nodes"][0], json!({}));
    }

    #[test]
    fn a_zero_origin_leaves_no_rotation_field() {
        let mut doc = json!({ "nodes": [
            { "rotation": [null, null, null, null], "children": [1] },
            { "extensions": { "RobotData": { "origin": { "rotation": { "r": 0, "p": null, "y": null } } } } }
        ]});
        let broken = find(&doc);
        rebuild(&mut doc, &broken);
        assert!(doc["nodes"][0].get("rotation").is_none());
    }

    #[test]
    fn a_transform_of_the_wrong_length_is_broken() {
        let mut doc = json!({ "nodes": [
            { "rotation": [], "translation": [1.0, 2.0], "scale": [1.0, 1.0, 1.0, 1.0] }
        ]});
        let broken = find(&doc);
        assert_eq!(
            broken,
            vec![BrokenNode {
                node: 0,
                rotation: true,
                translation: true,
                scale: true
            }]
        );
        rebuild(&mut doc, &broken);
        assert_eq!(doc["nodes"][0], json!({}));
    }

    #[test]
    fn a_valid_document_has_nothing_to_rebuild() {
        let doc = json!({ "nodes": [
            { "rotation": [0.0, 0.0, 0.0, 1.0], "translation": [1, 2, 3] },
            {}
        ]});
        assert!(find(&doc).is_empty());
    }
}
