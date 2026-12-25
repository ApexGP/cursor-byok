//! Pure protobuf wire parsing, policy field stripping, and Connect unary patching.
use bytes::Bytes;
use prost::Message;

use crate::{cursor::protocol::connect, Error, Result};

/// Official catalog fields that must not apply to appended BYOK models:
/// `disable_unused_models_after_n_hours`, `upgrade_unchanged_models_after_n_hours`,
/// `display_configuration`.
pub const CATALOG_POLICY_FIELDS: [u64; 3] = [12, 13, 15];

struct TopLevelField<'a> {
    number: u64,
    raw: &'a [u8],
}

/// Decodes a unary response body, applies `merge`, and re-encodes it while
/// preserving the original Connect framing. Only use this for small messages
/// whose fields are fully modeled; `AvailableModels` keeps the raw byte-append
/// path (`merge_response`) so unknown upstream fields survive.
pub fn merge_unary<M: Message + Default>(
    upstream_body: &Bytes,
    merge: impl FnOnce(&mut M),
) -> Result<Bytes> {
    let (framed, payload) = connect::unary_payload(upstream_body)?;
    let mut message = M::decode(payload).unwrap_or_default();
    merge(&mut message);
    Ok(connect::encode_unary(&message, framed))
}

/// Appends raw protobuf `extra` fields onto an upstream `AvailableModels` or
/// `GetUsableModels` response while preserving Connect framing and unknown
/// upstream fields.
///
/// Returns `(merged_body, has_upstream_models)`.
pub fn merge_response(
    upstream_body: &Bytes,
    extra: &[u8],
    strip_policy: bool,
    local_names: &[String],
) -> Result<(Bytes, bool)> {
    let (framed, payload) = connect::unary_payload(upstream_body)?;
    // `model_names` (field 1) is empty in real Cursor responses; the catalog
    // itself is the repeated `models` field (field 2).
    let upstream_models = !top_level_models(payload).is_empty();
    // Cursor's official picker filters models through `display_configuration`
    // and may auto-disable unused models. Both policies are only meaningful for
    // official IDs; leaving them in place hides appended BYOK models once the
    // Settings > Models page reloads the catalog.
    let payload = if strip_policy {
        strip_top_level_fields(payload, &CATALOG_POLICY_FIELDS)?
    } else {
        payload.to_vec()
    };
    let mut merged_payload = Vec::with_capacity(payload.len() + extra.len());
    merged_payload.extend_from_slice(&payload);
    merged_payload.extend_from_slice(extra);
    log_merged_catalog(&merged_payload, local_names);
    let body = connect::encode_unary_payload(merged_payload, framed);
    Ok((body, upstream_models))
}

/// Removes top-level protobuf fields whose field numbers appear in `doomed`
/// without decoding unknown fields.
pub fn strip_top_level_fields(payload: &[u8], doomed: &[u64]) -> Result<Vec<u8>> {
    let fields = parse_top_level(payload)?;
    let removed = fields
        .iter()
        .filter(|field| doomed.contains(&field.number))
        .map(|field| field.number)
        .collect::<Vec<_>>();
    if !removed.is_empty() {
        tracing::info!(
            fields = ?removed,
            "stripping Cursor model catalog policies that would hide BYOK models"
        );
    }
    let mut out = Vec::with_capacity(payload.len());
    for field in fields {
        if !doomed.contains(&field.number) {
            out.extend_from_slice(field.raw);
        }
    }
    Ok(out)
}

/// Extracts UTF-8 string values from top-level length-delimited fields matching `number`.
pub fn top_level_strings(payload: &[u8], number: u64) -> Vec<String> {
    parse_top_level(payload)
        .unwrap_or_default()
        .into_iter()
        .filter(|field| field.number == number)
        .filter_map(|field| read_length_delimited(field.raw))
        .filter_map(|bytes| std::str::from_utf8(bytes).ok().map(str::to_owned))
        .collect()
}

/// Names from the repeated `models` field (2). Real `AvailableModels` responses
/// leave `model_names` (field 1) empty, so this is the completeness signal.
pub fn top_level_models(payload: &[u8]) -> Vec<String> {
    parse_top_level(payload)
        .unwrap_or_default()
        .into_iter()
        .filter(|field| field.number == 2)
        .filter_map(|field| read_length_delimited(field.raw))
        .filter_map(|inner| top_level_strings(inner, 1).into_iter().next())
        .collect()
}

fn parse_top_level(payload: &[u8]) -> Result<Vec<TopLevelField<'_>>> {
    let mut fields = Vec::new();
    let mut pos = 0;
    while pos < payload.len() {
        let start = pos;
        let (tag, read) = read_varint(&payload[pos..])?;
        pos += read;
        let number = tag >> 3;
        let wire = tag & 7;
        if number == 0 {
            return Err(Error::Protocol("invalid protobuf field number 0".into()));
        }
        pos = match wire {
            0 => pos + read_varint(&payload[pos..])?.1,
            1 => advance_field(pos, 8, payload.len())?,
            2 => {
                let (length, read) = read_varint(&payload[pos..])?;
                advance_field(
                    pos + read,
                    usize::try_from(length).unwrap_or(usize::MAX),
                    payload.len(),
                )?
            }
            5 => advance_field(pos, 4, payload.len())?,
            _ => {
                return Err(Error::Protocol(format!(
                    "unsupported protobuf wire type {wire}"
                )))
            }
        };
        fields.push(TopLevelField {
            number,
            raw: &payload[start..pos],
        });
    }
    Ok(fields)
}

fn read_varint(bytes: &[u8]) -> Result<(u64, usize)> {
    let mut value = 0_u64;
    for (index, byte) in bytes.iter().take(10).enumerate() {
        value |= u64::from(byte & 0x7f) << (index * 7);
        if byte & 0x80 == 0 {
            return Ok((value, index + 1));
        }
    }
    Err(Error::Protocol("truncated protobuf varint".into()))
}

fn advance_field(pos: usize, length: usize, total: usize) -> Result<usize> {
    pos.checked_add(length)
        .filter(|next| *next <= total)
        .ok_or_else(|| Error::Protocol("truncated protobuf field".into()))
}

fn read_length_delimited(raw: &[u8]) -> Option<&[u8]> {
    let (tag, tag_len) = read_varint(raw).ok()?;
    if tag & 7 != 2 {
        return None;
    }
    let (length, length_len) = read_varint(raw.get(tag_len..)?).ok()?;
    let start = tag_len + length_len;
    let end = start.checked_add(usize::try_from(length).ok()?)?;
    raw.get(start..end)
}

fn log_merged_catalog(payload: &[u8], local_names: &[String]) {
    let model_names = top_level_strings(payload, 1);
    let models = top_level_models(payload);
    let missing_local = local_names
        .iter()
        .filter(|name| !models.contains(name))
        .cloned()
        .collect::<Vec<_>>();
    tracing::info!(
        model_count = models.len(),
        model_name_count = model_names.len(),
        missing_local = ?missing_local,
        "Cursor model catalog merged response"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::protocol::catalog::AvailableCppModelsResponse;

    #[test]
    fn merge_response_appends_local_models_and_reports_upstream_models() {
        // Real Cursor responses put the catalog in `models` (field 2) and
        // leave `model_names` (field 1) empty.
        let upstream_body = Bytes::from_static(&[0x12, 0x03, 0x0A, 0x01, b'o']);
        let local = [0x0A, 0x01, b'l', 0x12, 0x03, 0x0A, 0x01, b'l'];
        let (body, has_upstream_models) =
            merge_response(&upstream_body, &local, false, &["l".into()]).unwrap();
        assert!(has_upstream_models);
        let mut expected = upstream_body.to_vec();
        expected.extend_from_slice(&local);
        assert_eq!(body.as_ref(), expected.as_slice());
    }

    #[test]
    fn merge_response_preserves_connect_framing_and_strips_policies() {
        let raw_upstream = vec![
            0x12, 0x03, 0x0A, 0x01, b'o', // field 2: models("o")
            0x60, 0x18, // field 12: policy
            0x68, 0x18, // field 13: policy
            0x7A, 0x02, 0x08, 0x01, // field 15: policy
            0xA0, 0x01, 0x00, // field 20: preserved
        ];
        let framed_upstream = connect::encode_unary_payload(raw_upstream, true);
        let local = [0x12, 0x03, 0x0A, 0x01, b'l'];

        let (merged, has_upstream_models) =
            merge_response(&framed_upstream, &local, true, &["l".into()]).unwrap();
        assert!(has_upstream_models);

        let (framed, payload) = connect::unary_payload(&merged).unwrap();
        assert!(framed);
        let numbers = parse_top_level(payload)
            .unwrap()
            .into_iter()
            .map(|field| field.number)
            .collect::<Vec<_>>();
        assert_eq!(numbers, vec![2, 20, 2]);
        assert_eq!(top_level_models(payload), vec!["o", "l"]);
    }

    #[test]
    fn merge_unary_preserves_framed_and_unframed_bodies() {
        let initial = AvailableCppModelsResponse {
            models: vec!["official".into()],
            default_model: Some("official".into()),
        };

        for framed in [false, true] {
            let upstream = connect::encode_unary(&initial, framed);
            let merged = merge_unary(&upstream, |message: &mut AvailableCppModelsResponse| {
                message.models.push("local".into());
                message.default_model = Some("local".into());
            })
            .unwrap();
            let (out_framed, payload) = connect::unary_payload(&merged).unwrap();
            assert_eq!(out_framed, framed);
            let decoded = AvailableCppModelsResponse::decode(payload).unwrap();
            assert_eq!(decoded.models, vec!["official", "local"]);
            assert_eq!(decoded.default_model.as_deref(), Some("local"));
        }

        let compressed = Bytes::from_static(&[1, 0, 0, 0, 1, 0]);
        assert!(merge_unary(&compressed, |_: &mut AvailableCppModelsResponse| {}).is_err());
    }

    #[test]
    fn catalog_completeness_uses_the_models_field() {
        assert!(top_level_models(&[]).is_empty());
        // A `model_names`-only payload is not a usable catalog.
        assert!(top_level_models(&[0x0A, 0x01, b'a']).is_empty());
        assert_eq!(top_level_models(&[0x12, 0x03, 0x0A, 0x01, b'a']), vec!["a"]);
    }

    #[test]
    fn strips_only_catalog_policy_fields_from_the_upstream_wire() {
        let payload = [
            0x0A, 0x01, b'a', // field 1: model_names
            0x12, 0x02, 0x08, 0x01, // field 2: models
            0x60, 0x18, // field 12: disable_unused_models_after_n_hours
            0x68, 0x18, // field 13: upgrade_unchanged_models_after_n_hours
            0x7A, 0x02, 0x08, 0x01, // field 15: display_configuration
            0xA0, 0x01, 0x00, // field 20: unrelated scalar
        ];
        let stripped = strip_top_level_fields(&payload, &CATALOG_POLICY_FIELDS).unwrap();
        let numbers = parse_top_level(&stripped)
            .unwrap()
            .into_iter()
            .map(|field| field.number)
            .collect::<Vec<_>>();
        assert_eq!(numbers, vec![1, 2, 20]);
    }

    #[test]
    fn rejects_truncated_catalog_wire_data() {
        assert!(strip_top_level_fields(&[0x7A, 0x05, 0x00], &CATALOG_POLICY_FIELDS).is_err());
        assert!(strip_top_level_fields(&[0x08], &CATALOG_POLICY_FIELDS).is_err());
    }
}
