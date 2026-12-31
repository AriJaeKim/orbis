//! One bounded page of delegates with its paging fields. The mailbox refuses to
//! trust a cut-off directory, so the fields must reach the renderer unchanged.
use super::{DELEGATES_ROUTE, DaemonClientError, DaemonErrorCode, LocalApi, request_object_client};
use serde_json::{Map, Value};

const MAX_ROWS: u16 = 500;

pub fn list_delegate_directory(api: &LocalApi, limit: u16) -> Result<Value, DaemonClientError> {
    if !(1..=MAX_ROWS).contains(&limit) {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let path = format!("{DELEGATES_ROUTE}?limit={limit}");
    directory(request_object_client(api, "GET", &path, None)?)
}

fn directory(mut reply: Map<String, Value>) -> Result<Value, DaemonClientError> {
    if !reply.get("delegates").is_some_and(Value::is_array) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    reply.retain(|key, _| matches!(key.as_str(), "delegates" | "has_more" | "next_cursor"));
    Ok(Value::Object(reply))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(reply: Value) -> Result<Value, DaemonClientError> {
        directory(reply.as_object().unwrap().clone())
    }

    #[test]
    fn keeps_the_paging_fields_and_rejects_a_malformed_page() {
        let page = json!({"schema_version": 1, "delegates": [{"id": "d"}], "total": 9, "has_more": true, "next_cursor": "aa"});
        assert_eq!(
            parse(page).unwrap(),
            json!({"delegates": [{"id": "d"}], "has_more": true, "next_cursor": "aa"})
        );
        // Daemons without paging send neither field. Do not invent them.
        assert_eq!(
            parse(json!({"delegates": []})).unwrap(),
            json!({"delegates": []})
        );
        for bad in [json!({}), json!({"delegates": null, "has_more": false})] {
            assert_eq!(
                parse(bad).unwrap_err().code,
                DaemonErrorCode::MalformedResponse
            );
        }
    }
}
