use super::{Context, params::Parameters};

use serde_json::{Value, json};

pub(super) struct Query<'a> {
    credential: (&'static str, String, bool),
    mysql: bool,
    sql: &'a str,
    params: Parameters,
    transaction: bool,
    empty_as_null: bool,
    large_as_numbers: bool,
}

/// Return (lookup key, is_id). Keep the two namespaces separate even when
/// a credential name happens to be another credential's id.
pub fn credential_ref(node: &Value) -> Result<(&str, bool), String> {
    let kind = super::credential_type(node).ok_or("unknown credential type")?;
    let credential = &node["credentials"][kind];
    if credential.as_object().is_some_and(|reference| {
        reference
            .keys()
            .any(|key| !matches!(key.as_str(), "id" | "name"))
    }) {
        return Err("use a credential reference containing only id and name".into());
    }
    if let Some(id) = credential.get("id").filter(|id| !id.is_null() && id != &"") {
        return id
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(|s| (s, true))
            .ok_or_else(|| "invalid credential id".into());
    }
    credential["name"]
        .as_str()
        .or_else(|| credential.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| (s, false))
        .ok_or_else(|| "missing credential id or name".into())
}

impl<'a> Query<'a> {
    pub fn parse(node: &'a Value) -> Result<Self, String> {
        let (key, is_id) = credential_ref(node)?;
        let params = &node["parameters"];
        if params
            .get("operation")
            .is_some_and(|op| op != "executeQuery")
        {
            return Err("only executeQuery is supported".into());
        }
        let sql = params["query"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("query is required")?;
        if sql.contains("{{") {
            return Err(
                "use $1, $2, ... in SQL and bind expressions via options.queryReplacement".into(),
            );
        }
        let sql = sql.strip_prefix('=').unwrap_or(sql).trim();
        if sql.is_empty() {
            return Err("query is required".into());
        }

        let opts = &params["options"];
        if !opts.is_null() && !opts.is_object() {
            return Err("options must be an object".into());
        }
        if let Some(options) = opts.as_object() {
            for key in options.keys() {
                match key.as_str() {
                    "queryBatching"
                    | "queryReplacement"
                    | "largeNumbersOutput"
                    | "replaceEmptyStrings"
                    | "treatQueryParametersInSingleQuotesAsText" => {}
                    _ => return Err(format!("unsupported SQL option: {key}")),
                }
            }
        }
        let transaction = match opts.get("queryBatching") {
            None => true,
            Some(v) if v == "transaction" || v == "single" => true,
            Some(v) if v == "independently" => false,
            _ => return Err("queryBatching must be single, transaction or independently".into()),
        };
        let large_as_numbers = match opts.get("largeNumbersOutput") {
            None => false,
            Some(v) if v == "text" => false,
            Some(v) if v == "numbers" => true,
            _ => return Err("largeNumbersOutput must be numbers or text".into()),
        };
        let empty_as_null = match opts.get("replaceEmptyStrings") {
            None => false,
            Some(v) => v.as_bool().ok_or("replaceEmptyStrings must be boolean")?,
        };
        Ok(Self {
            credential: (super::credential_type(node).unwrap(), key.to_owned(), is_id),
            mysql: super::credential_type(node) == Some("mySql"),
            sql,
            params: Parameters::parse(&opts["queryReplacement"])?,
            transaction,
            empty_as_null,
            large_as_numbers,
        })
    }

    pub async fn run(&self, ctx: &Context<'_>, input: &[&Value]) -> Result<Vec<Value>, String> {
        let credential = ctx.credentials.get(&self.credential).ok_or(if self.mysql {
            "MySQL credential not found"
        } else {
            "Postgres credential not found"
        })?;
        let params = self.params.bind_lenient(ctx, input, self.empty_as_null)?;
        let batches = if self.mysql {
            crate::mysql::execute(
                credential,
                self.sql,
                &params,
                self.transaction,
                self.large_as_numbers,
            )
            .await?
        } else {
            crate::sqlnode::execute(
                credential,
                self.sql,
                &params,
                self.transaction,
                self.large_as_numbers,
            )
            .await?
        };
        let mut items = Vec::new();
        for (i, rows) in batches.into_iter().enumerate() {
            for row in rows {
                let mut item = json!({"pairedItem":{"item":i}});
                item["json"] = row;
                items.push(item);
            }
        }
        Ok(items)
    }
}
