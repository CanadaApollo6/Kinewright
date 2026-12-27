use super::{check_cancel, invalid, valid_name};
use gltf::json::{Value, deserialize};
use gltf::{
    Document, Semantic,
    animation::Property,
    json::{Root, validation::Checked},
    material::AlphaMode,
};
use kinewright_core::{MODEL_BYTE_LIMIT, MediaError};
use std::borrow::Cow;

pub(super) fn read<'a>(
    bytes: &'a [u8],
    cancelled: &dyn Fn() -> bool,
) -> Result<(Document, Cow<'a, [u8]>), MediaError> {
    if bytes.len() as u64 > MODEL_BYTE_LIMIT {
        return Err(invalid("Reduce the GLB to 64 MiB or less."));
    }
    // gltf 1.4.1 subtracts the header size from the declared length unchecked.
    if bytes.len() < 12 || bytes[8..12] != u32::try_from(bytes.len()).unwrap().to_le_bytes() {
        return Err(invalid("Invalid GLB length."));
    }
    let glb = gltf::binary::Glb::from_slice(bytes)
        .map_err(|_| invalid("Choose a valid GLB 2.0 file."))?;
    let bin = glb
        .bin
        .ok_or_else(|| invalid("Embed the model data in the GLB."))?;
    if !glb.json.len().is_multiple_of(4)
        || !bin.len().is_multiple_of(4)
        || 28 + glb.json.len() + bin.len() != bytes.len()
    {
        return Err(invalid("Invalid GLB chunk lengths."));
    }
    if glb.json.len() > 4 * 1024 * 1024
        || glb
            .json
            .iter()
            .filter(|b| matches!(b, b'{' | b'[' | b','))
            .count()
            > 262_144
    {
        return Err(invalid("Simplify the GLB scene description."));
    }
    let json: Value =
        deserialize::from_slice(&glb.json).map_err(|_| invalid("Invalid GLB JSON."))?;
    check_cancel(cancelled)?;
    check_numbers(&json)?;
    let mut root: Root =
        deserialize::from_value(json).map_err(|_| invalid("Invalid GLB scene description."))?;
    check_features(&mut root)?;
    let [buffer] = root.buffers.as_slice() else {
        return Err(invalid("Embed one binary buffer in the GLB."));
    };
    let length =
        usize::try_from(buffer.byte_length.0).map_err(|_| invalid("Invalid GLB buffer size."))?;
    if length == 0
        || length > bin.len()
        || bin.len() - length > 3
        || bin[length..].iter().any(|&byte| byte != 0)
    {
        return Err(invalid("Invalid GLB binary buffer length."));
    }
    let doc =
        Document::from_json(root).map_err(|_| invalid("Invalid glTF references or attributes."))?;
    check_ranges(&doc, &bin[..length], cancelled)?;
    Ok((doc, bin))
}

// gltf-json narrows integer indices and component codes with an unchecked cast.
fn check_numbers(value: &Value) -> Result<(), MediaError> {
    match value {
        Value::Number(n) if n.as_u64().is_some_and(|n| n > u64::from(u32::MAX)) => {
            return Err(invalid("GLB integer exceeds the supported range."));
        }
        Value::Array(values) => {
            for item in values {
                check_numbers(item)?;
            }
        }
        Value::Object(fields) => {
            for (key, item) in fields {
                if key == "extensions" {
                    if item
                        .as_object()
                        .is_some_and(|map| map.keys().any(|name| compressed(name)))
                    {
                        return Err(invalid("Export the GLB without mesh compression."));
                    }
                } else if key != "extras" {
                    check_numbers(item)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn compressed(name: &str) -> bool {
    matches!(
        name,
        "KHR_draco_mesh_compression" | "EXT_meshopt_compression" | "KHR_meshopt_compression"
    )
}

fn check_features(root: &mut Root) -> Result<(), MediaError> {
    if root.asset.version != "2.0"
        || root
            .asset
            .min_version
            .as_deref()
            .is_some_and(|v| v != "2.0")
    {
        return Err(invalid("Export the model as GLB 2.0."));
    }
    if root
        .extensions_used
        .iter()
        .chain(&root.extensions_required)
        .any(|name| compressed(name))
    {
        return Err(invalid("Export the GLB without mesh compression."));
    }
    if !root.extensions_required.is_empty() {
        return Err(invalid("Export the GLB without required extensions."));
    }
    root.extensions_used.sort_unstable();
    root.extensions_used.dedup();
    if root.extensions_used.len() > 64 || root.extensions_used.iter().any(|s| !valid_name(s)) {
        return Err(invalid("Invalid GLB extension list."));
    }
    if root.buffers.iter().any(|b| b.uri.is_some()) || root.images.iter().any(|i| i.uri.is_some()) {
        return Err(invalid("Embed buffers and images directly in the GLB."));
    }
    if !root.skins.is_empty() || root.nodes.iter().any(|n| n.skin.is_some()) {
        return Err(invalid("Export the model without skinning."));
    }
    if root
        .materials
        .iter()
        .any(|m| m.alpha_mode == Checked::Valid(AlphaMode::Blend))
    {
        return Err(invalid(
            "Replace blended materials with opaque or cut-out materials.",
        ));
    }
    if root.nodes.iter().any(|n| n.weights.is_some())
        || root
            .meshes
            .iter()
            .any(|m| m.weights.is_some() || m.primitives.iter().any(|p| p.targets.is_some()))
    {
        return Err(invalid("Export the model without shape keys."));
    }
    // The pinned validator indexes POSITION before reporting a bad reference,
    // and omits channel targets from animation validation.
    for p in root.meshes.iter().flat_map(|m| &m.primitives) {
        let pos = p
            .attributes
            .get(&Checked::Valid(Semantic::Positions))
            .and_then(|&index| root.get(index))
            .ok_or_else(|| invalid("Missing or invalid GLB positions."))?;
        for bound in [&pos.min, &pos.max] {
            if !bound
                .as_ref()
                .and_then(Value::as_array)
                .is_some_and(|a| a.len() == 3 && a.iter().all(Value::is_number))
            {
                return Err(invalid("Invalid GLB position bounds."));
            }
        }
    }
    for channel in root.animations.iter().flat_map(|a| &a.channels) {
        match channel.target.path {
            Checked::Valid(Property::MorphTargetWeights) => {
                return Err(invalid("Export the animation without shape keys."));
            }
            Checked::Invalid => return Err(invalid("Invalid GLB animation path.")),
            Checked::Valid(_) => {}
        }
        if root
            .get(channel.target.node)
            .is_none_or(|node| node.matrix.is_some())
        {
            return Err(invalid("Invalid GLB animation target."));
        }
    }
    Ok(())
}

fn check_ranges(
    doc: &Document,
    bin: &[u8],
    cancelled: &dyn Fn() -> bool,
) -> Result<(), MediaError> {
    for view in doc.views() {
        if view.length() == 0
            || view
                .offset()
                .checked_add(view.length())
                .is_none_or(|end| end > bin.len())
            || view
                .stride()
                .is_some_and(|stride| !stride.is_multiple_of(4))
        {
            return Err(invalid("Invalid GLB buffer view."));
        }
    }
    let mut sparse_left = 1_500_000;
    for a in doc.accessors() {
        check_cancel(cancelled)?;
        if !(1..=1_500_000).contains(&a.count()) {
            return Err(invalid("Invalid or oversized GLB accessor."));
        }
        let component = a.data_type().size();
        if let Some(view) = a.view() {
            check_span(&view, a.offset(), a.size(), component, a.count())?;
        } else if a.offset() != 0 {
            return Err(invalid("Invalid GLB accessor offset."));
        }
        if let Some(sparse) = a.sparse() {
            let n = sparse.count();
            let indices = sparse.indices();
            let values = sparse.values();
            let view = indices.view();
            if n == 0
                || n > a.count()
                || n > sparse_left
                || view.stride().is_some()
                || values.view().stride().is_some()
            {
                return Err(invalid("Invalid or oversized sparse GLB accessor."));
            }
            sparse_left -= n;
            let width = indices.index_type().size();
            check_span(&view, indices.offset(), width, width, n)?;
            check_span(&values.view(), values.offset(), a.size(), component, n)?;
            let start = view.offset() + indices.offset();
            let mut previous = None;
            for chunk in bin[start..start + n * width].chunks_exact(width) {
                let mut bytes = [0; 4];
                bytes[..width].copy_from_slice(chunk);
                let index = u32::from_le_bytes(bytes) as usize;
                if index >= a.count() || previous.is_some_and(|prev| prev >= index) {
                    return Err(invalid("Invalid sparse GLB indices."));
                }
                previous = Some(index);
            }
        }
    }
    Ok(())
}

fn check_span(
    view: &gltf::buffer::View<'_>,
    offset: usize,
    size: usize,
    alignment: usize,
    count: usize,
) -> Result<(), MediaError> {
    let stride = view.stride().unwrap_or(size);
    if stride < size
        || !offset.is_multiple_of(alignment)
        || !view.offset().is_multiple_of(alignment)
        || offset
            .checked_add((count - 1) * stride + size)
            .is_none_or(|end| end > view.length())
    {
        return Err(invalid(
            "GLB accessor falls outside its buffer view or is misaligned.",
        ));
    }
    Ok(())
}
