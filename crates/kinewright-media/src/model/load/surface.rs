use super::{Material, Texture, Wrap, check_cancel, invalid};
use gltf::{
    Semantic,
    material::AlphaMode,
    texture::{MagFilter, MinFilter, WrappingMode},
};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage};
use kinewright_core::{MODEL_BYTE_LIMIT, MediaError};
use std::io::Cursor;

pub(super) fn images(
    doc: &gltf::Document,
    bin: &[u8],
    primitives: &mut [super::Primitive],
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<RgbaImage>, MediaError> {
    if doc.images().len() > 128 {
        return Err(invalid("Reduce the GLB to 128 embedded images."));
    }
    // Alternative images for optional extensions need not be decodable.
    // Pack only the core textures sampled by the selected scene.
    let mut slots = vec![None; doc.images().len()];
    let mut sources = Vec::new();
    for part in primitives {
        let m = &mut part.material;
        for texture in [
            &mut m.color_map,
            &mut m.metallic_roughness_map,
            &mut m.normal_map,
            &mut m.occlusion_map,
            &mut m.emissive_map,
        ]
        .into_iter()
        .flatten()
        {
            let source = texture.image;
            texture.image = *slots[source].get_or_insert_with(|| {
                sources.push(source);
                sources.len() - 1
            });
        }
    }
    let mut images = Vec::with_capacity(sources.len());
    let mut pixels = 0_u64;
    let mut encoded = 0_u64;
    for index in sources {
        let source = &doc.as_json().images[index];
        check_cancel(cancelled)?;
        let format = match source.mime_type.as_ref().map(|mime| mime.0.as_str()) {
            Some("image/png") => ImageFormat::Png,
            Some("image/jpeg") => ImageFormat::Jpeg,
            _ => return Err(invalid("Embed PNG or JPEG textures in the GLB.")),
        };
        let view = source
            .buffer_view
            .and_then(|index| doc.views().nth(index.value()))
            .filter(|view| view.stride().is_none())
            .ok_or_else(|| invalid("Invalid GLB image buffer."))?;
        encoded += view.length() as u64;
        if encoded > MODEL_BYTE_LIMIT {
            return Err(invalid("Reduce the total encoded texture size to 64 MiB."));
        }
        let data = &bin[view.offset()..view.offset() + view.length()];
        let mut reader = ImageReader::with_format(Cursor::new(data), format);
        let mut limits = Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(4096);
        limits.max_alloc = Some(160 * 1024 * 1024);
        reader.limits(limits);
        let decoder = reader
            .into_decoder()
            .map_err(|_| invalid("Use valid GLB textures up to 4096 pixels per side."))?;
        let (w, h) = decoder.dimensions();
        pixels += u64::from(w) * u64::from(h);
        if w == 0 || h == 0 || pixels > 32 * 1024 * 1024 {
            return Err(invalid(
                "Use nonempty textures with at most 33,554,432 pixels in total.",
            ));
        }
        let image = DynamicImage::from_decoder(decoder)
            .map_err(|_| invalid("Could not decode a GLB texture."))?;
        check_cancel(cancelled)?;
        images.push(image.into_rgba8());
    }
    Ok(images)
}

fn wrap(mode: WrappingMode) -> Wrap {
    match mode {
        WrappingMode::ClampToEdge => Wrap::Clamp,
        WrappingMode::MirroredRepeat => Wrap::Mirror,
        WrappingMode::Repeat => Wrap::Repeat,
    }
}

fn texture(source: &gltf::Texture<'_>, uv: u32) -> Texture {
    let sampler = source.sampler();
    let nearest = match sampler.mag_filter() {
        Some(filter) => filter == MagFilter::Nearest,
        None => matches!(
            sampler.min_filter(),
            Some(
                MinFilter::Nearest
                    | MinFilter::NearestMipmapNearest
                    | MinFilter::NearestMipmapLinear
            )
        ),
    };
    Texture {
        image: source.source().index(),
        uv,
        wrap_s: wrap(sampler.wrap_s()),
        wrap_t: wrap(sampler.wrap_t()),
        nearest,
    }
}

pub(super) fn material(part: &gltf::Primitive<'_>) -> Result<Material, MediaError> {
    let m = part.material();
    let pbr = m.pbr_metallic_roughness();
    let map = |info: gltf::texture::Info<'_>| texture(&info.texture(), info.tex_coord());
    let mat = Material {
        base_color: pbr.base_color_factor(),
        metallic: pbr.metallic_factor(),
        roughness: pbr.roughness_factor(),
        emissive: m.emissive_factor(),
        normal_scale: m.normal_texture().map_or(1., |t| t.scale()),
        occlusion_strength: m.occlusion_texture().map_or(1., |t| t.strength()),
        alpha_cutoff: (m.alpha_mode() == AlphaMode::Mask).then(|| m.alpha_cutoff().unwrap_or(0.5)),
        double_sided: m.double_sided(),
        color_map: pbr.base_color_texture().map(map),
        metallic_roughness_map: pbr.metallic_roughness_texture().map(map),
        normal_map: m
            .normal_texture()
            .map(|t| texture(&t.texture(), t.tex_coord())),
        emissive_map: m.emissive_texture().map(map),
        occlusion_map: m
            .occlusion_texture()
            .map(|t| texture(&t.texture(), t.tex_coord())),
    };
    if !mat
        .base_color
        .into_iter()
        .chain(mat.emissive)
        .chain([mat.metallic, mat.roughness, mat.occlusion_strength])
        .all(|value| (0.0..=1.).contains(&value))
        || !mat.normal_scale.is_finite()
        || m.alpha_cutoff().is_some_and(|v| !v.is_finite() || v < 0.)
    {
        return Err(invalid("Invalid GLB material factors."));
    }
    for tex in [
        mat.color_map,
        mat.metallic_roughness_map,
        mat.normal_map,
        mat.emissive_map,
        mat.occlusion_map,
    ]
    .into_iter()
    .flatten()
    {
        if tex.uv > 1 || part.get(&Semantic::TexCoords(tex.uv)).is_none() {
            return Err(invalid("Supply the texture coordinates in UV set 0 or 1."));
        }
    }
    Ok(mat)
}
