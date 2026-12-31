use fw_http_proto::{Response, error};
use serde_json::Value;

/// One response selector per GET. Only keys from the route's wire schema are selectable.
pub(crate) enum ReadView<'a> {
    Full,
    Compact,
    Summary,
    Fields(Vec<&'a str>),
}

impl<'a> ReadView<'a> {
    pub(crate) fn parse(query: Option<&'a str>, allowed: &[&str]) -> Result<Self, Response> {
        match query.unwrap_or_default() {
            "" => Ok(Self::Full),
            "compact=1" | "compact=true" => Ok(Self::Compact),
            "summary=1" | "summary=true" => Ok(Self::Summary),
            "compact=0" | "compact=false" | "summary=0" | "summary=false" => Ok(Self::Full),
            q => {
                let Some(list) = q.strip_prefix("fields=") else {
                    return Err(error(400, "unknown_query_parameter"));
                };
                let mut fields = Vec::new();
                for key in list.split(',') {
                    if !allowed.contains(&key) || fields.contains(&key) {
                        return Err(error(400, "invalid_fields"));
                    }
                    fields.push(key);
                }
                Ok(Self::Fields(fields))
            }
        }
    }

    pub(crate) fn project(&self, row: &mut Value, compact: &[&str], summary: &[&str]) {
        let keys = match self {
            Self::Full => return,
            Self::Compact => compact,
            Self::Summary => summary,
            Self::Fields(keys) => keys,
        };
        if let Some(map) = row.as_object_mut() {
            map.retain(|key, _| keys.contains(&key.as_str()));
        }
    }
}
