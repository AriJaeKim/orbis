use fw_http_proto::{Response, error};
use serde_json::Value;

/// One response selector per GET. Only keys from the route's wire schema are selectable.
pub(crate) enum ReadView<'a> {
    Full,
    Compact,
    Summary,
    Fields(&'a str),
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
                // Route schemas are small. Borrow the validated query for projection.
                for (i, key) in list.split(',').enumerate() {
                    if !allowed.contains(&key) || list.split(',').take(i).any(|prev| prev == key) {
                        return Err(error(400, "invalid_fields"));
                    }
                }
                Ok(Self::Fields(list))
            }
        }
    }

    pub(crate) fn project(&self, row: &mut Value, compact: &[&str], summary: &[&str]) {
        if let Some(map) = row.as_object_mut() {
            match self {
                Self::Full => {}
                Self::Compact => map.retain(|key, _| compact.contains(&key.as_str())),
                Self::Summary => map.retain(|key, _| summary.contains(&key.as_str())),
                Self::Fields(list) => {
                    map.retain(|key, _| list.split(',').any(|field| field == key))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn selectors_borrow_fields_and_project_without_copying_values() {
        let query = "fields=id,name";
        let allowed = ["id", "name", "body"];
        let view = ReadView::parse(Some(query), &allowed).unwrap();
        let ReadView::Fields(list) = view else {
            panic!("missing fields")
        };
        assert!(std::ptr::eq(list, &query["fields=".len()..]));
        let mut row = json!({"id": 1, "name": "first", "body": "text"});
        let name = row["name"].as_str().unwrap().as_ptr();
        view.project(&mut row, &[], &[]);
        assert_eq!(row, json!({"id": 1, "name": "first"}));
        assert_eq!(row["name"].as_str().unwrap().as_ptr(), name);
        for invalid in [
            "fields=",
            "fields=id,id",
            "fields=name,id,name",
            "fields=unknown",
        ] {
            assert!(ReadView::parse(Some(invalid), &allowed).is_err());
        }
    }
}
