use std::collections::BTreeSet;

use kinewright_core::{CompositeShot, SolidColor, TemplateFields};

use super::{Field, Part, changes_by_layer};

pub(crate) fn named_part(shot: &CompositeShot, name: &str) -> Result<Part, String> {
    let TemplateFields::Selected(fields) = &shot.template_fields else {
        return Err(
            "This shot has no named fields. Use the clip IDs from get_composite_shot.".into(),
        );
    };
    fields
        .iter()
        .find(|field| field.name.eq_ignore_ascii_case(name))
        .map(Part::of)
        .ok_or_else(|| {
            "No editable field has that name. Check the names in Template fields.".into()
        })
}

/// Fill a copy draft from two tab-separated columns, keeping fields omitted from the table.
/// Returns the number of rows applied.
///
/// # Errors
///
/// Leaves the entire draft unchanged if a row is malformed, repeated or invalid for this shot.
pub fn fill_from_table(
    shot: &CompositeShot,
    fields: &mut [Field],
    table: &str,
) -> Result<usize, String> {
    if table.is_empty() {
        return Err("Paste a field name and a value in two columns.".into());
    }
    let mut draft = fields.to_vec();
    let mut seen = BTreeSet::new();
    for (index, line) in table.lines().enumerate() {
        let row = index + 1;
        let (name, value) = line
            .split_once('\t')
            .filter(|(_, value)| !value.contains(['\t', '\r']))
            .ok_or_else(|| format!("Row {row} needs two columns separated by a tab."))?;
        if name.is_empty() {
            return Err(format!(
                "Row {row} needs a field name. Leave out blank rows."
            ));
        }
        let part = named_part(shot, name).map_err(|reason| format!("Row {row}. {reason}"))?;
        if !seen.insert(part) {
            return Err(format!(
                "Row {row} repeats an earlier field. Use each name once."
            ));
        }
        let field = draft
            .iter_mut()
            .find(|field| field.part() == part)
            .ok_or_else(|| format!("Row {row} refers to a field missing from this copy."))?;
        match field {
            Field::Text { value: text, .. } => value.clone_into(text),
            Field::Color { value: color, .. } | Field::Outline { value: color, .. } => {
                *color = hex_color(value)
                    .ok_or_else(|| format!("Row {row} needs a colour like #14526B."))?;
            }
        }
        changes_by_layer(shot, std::slice::from_ref(field))
            .map_err(|reason| format!("Row {row}. {reason}"))?;
    }
    fields.swap_with_slice(&mut draft);
    Ok(seen.len())
}

fn hex_color(value: &str) -> Option<SolidColor> {
    let digits = value.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let [_, r, g, b] = u32::from_str_radix(digits, 16).ok()?.to_be_bytes();
    Some(SolidColor { r, g, b })
}
