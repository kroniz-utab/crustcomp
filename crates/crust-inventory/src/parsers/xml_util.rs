use std::path::Path;

use quick_xml::XmlVersion;
use quick_xml::events::BytesStart;

use crate::error::InventoryError;

/// Extract an attribute value by local name from an XML start/empty tag.
pub(crate) fn attr_value(
    tag: &BytesStart<'_>,
    attr_name: &str,
    format: &'static str,
    path: &Path,
) -> Result<Option<String>, InventoryError> {
    for attr in tag.attributes() {
        let attr = attr.map_err(|err| InventoryError::Parse {
            format,
            path: path.to_path_buf(),
            reason: format!("malformed XML attribute: {err}"),
        })?;
        if attr.key.local_name().as_ref() == attr_name {
            let decoded = attr
                .normalized_value(XmlVersion::Implicit1_0)
                .map_err(|err| InventoryError::Parse {
                    format,
                    path: path.to_path_buf(),
                    reason: format!("invalid XML attribute value for '{attr_name}': {err}"),
                })?;
            return Ok(Some(decoded.into_owned()));
        }
    }
    Ok(None)
}

/// Extract a required attribute value by local name.
pub(crate) fn required_attr(
    tag: &BytesStart<'_>,
    attr_name: &str,
    element_name: &str,
    format: &'static str,
    path: &Path,
) -> Result<String, InventoryError> {
    attr_value(tag, attr_name, format, path)?.ok_or_else(|| InventoryError::Parse {
        format,
        path: path.to_path_buf(),
        reason: format!("<{element_name}> missing required '{attr_name}' attribute"),
    })
}

/// Parse an XML element's numeric text into `f64`.
pub(crate) fn parse_f64(
    text: &str,
    field: &str,
    format: &'static str,
    path: &Path,
) -> Result<f64, InventoryError> {
    text.trim()
        .parse::<f64>()
        .map_err(|err| InventoryError::Parse {
            format,
            path: path.to_path_buf(),
            reason: format!("invalid float in <{field}> ('{text}'): {err}"),
        })
}
