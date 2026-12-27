use axum::Json;
use serde_json::{Map, Value, json};
use std::collections::HashSet;

const SET_TYPE: &str = "n8n-nodes-base.set";
const IF_TYPE: &str = "n8n-nodes-base.if";
const STICKY_TYPE: &str = "n8n-nodes-base.stickyNote";

pub(super) async fn preview(Json(input): Json<Value>) -> Json<Value> {
    let documents = extract_documents(&input);
    if documents.is_empty() || documents.len() > 100 {
        return Json(
            json!({"data":[{"workflow":null,"errors":["请选择 1 到 100 个工作流"],"warnings":[]}]}),
        );
    }
    let mut data = Vec::with_capacity(documents.len());

    for document in documents {
        let workflow = coerce_workflow(document);

        let Some(mut flow) = workflow.as_object().cloned().map(Value::Object) else {
            data.push(json!({
                "workflow": Value::Null,
                "errors": ["工作流必须是 JSON 对象"],
                "warnings": [],
            }));
            continue;
        };

        let mut errors = Vec::new();
        let mut warnings = Vec::new();

        strip_read_only_fields(&mut flow);
        if let Err(error) = upgrade(&mut flow) {
            data.push(json!({
                "workflow": Value::Null,
                "errors": [error],
                "warnings": warnings,
            }));
            continue;
        }

        remove_sticky_notes(&mut flow, &mut warnings);
        sanitize_credentials(&mut flow, &mut warnings);

        // 图不合法时继续校验触发器没有意义：注册表解析假设节点已经有 name/type，
        // 过去这条路径上的 unwrap 会把整个批量请求打成 500。先图、后触发器。
        match crate::engine::validate(&flow) {
            Ok(()) => {
                if let Err(error) = crate::triggers::validate(&flow) {
                    errors.push(format!("触发器校验失败：{error}"));
                }
            }
            Err(error) => errors.push(format!("执行图校验失败：{error}")),
        }

        // Validation used temporary references only. Never return a usable
        // credential name or id that could bind to a different installation.
        if let Some(nodes) = flow["nodes"].as_array_mut() {
            for node in nodes {
                if let Some(m) = node.as_object_mut() {
                    m.remove("credentials");
                }
            }
        }
        data.push(json!({
            "workflow": flow,
            "errors": errors,
            "warnings": warnings,
        }));
    }

    Json(json!({ "data": data }))
}

pub(super) fn upgrade(flow: &mut Value) -> Result<(), String> {
    if !flow.is_object() {
        return Err("工作流必须是 JSON 对象".into());
    }

    reject_dangerous_keys(flow, "$")?;

    let Some(nodes) = flow.get_mut("nodes") else {
        return Ok(());
    };

    if !nodes.is_array() {
        return Err("nodes 必须是数组".into());
    }

    for (index, node) in nodes.as_array_mut().unwrap().iter_mut().enumerate() {
        let Some(node_map) = node.as_object_mut() else {
            return Err(format!("nodes[{index}] 必须是对象"));
        };

        let name = node_map
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("未命名节点")
            .to_string();
        let kind = node_map
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if !matches!(kind.as_str(), SET_TYPE | IF_TYPE) {
            continue;
        }
        let Some(p) = node_map
            .get_mut("parameters")
            .and_then(Value::as_object_mut)
        else {
            continue;
        };
        let version = match kind.as_str() {
            SET_TYPE if p.contains_key("values") => {
                upgrade_set(p, index).map_err(|e| format!("节点 {name} · {e}"))?;
                3.4
            }
            IF_TYPE
                if p.get("conditions").is_some_and(|c| {
                    c.get("conditions").is_none()
                        || ["number", "boolean", "string"]
                            .iter()
                            .any(|key| c.get(key).is_some())
                }) =>
            {
                upgrade_if(p).map_err(|e| format!("节点 {name} · {e}"))?;
                2.2
            }
            _ => continue,
        };
        node_map.insert("typeVersion".into(), json!(version));
    }

    Ok(())
}

fn extract_documents(input: &Value) -> Vec<Value> {
    if let Some(items) = input.as_array() {
        return items.clone();
    }

    let Some(object) = input.as_object() else {
        return vec![input.clone()];
    };

    for key in ["data", "workflows", "items"] {
        if let Some(items) = object.get(key).and_then(Value::as_array) {
            return items.clone();
        }
    }

    if let Some(data) = object.get("data").filter(|value| value.is_object()) {
        return vec![data.clone()];
    }

    if let Some(workflow) = object.get("workflow").filter(|value| value.is_object()) {
        return vec![workflow.clone()];
    }

    vec![input.clone()]
}

fn coerce_workflow(value: Value) -> Value {
    if value.get("nodes").and_then(Value::as_array).is_some() {
        return value;
    }

    if let Some(workflow) = value.get("workflow").filter(|value| value.is_object()) {
        return workflow.clone();
    }

    value
}

fn reject_dangerous_keys(value: &Value, path: &str) -> Result<(), String> {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if matches!(key.as_str(), "__proto__" | "constructor" | "prototype") {
                    return Err(format!("拒绝原型污染危险字段：{path}.{key}"));
                }

                let child_path = format!("{path}.{key}");
                reject_dangerous_keys(child, &child_path)?;
            }
        }
        Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                reject_dangerous_keys(child, &format!("{path}[{index}]"))?;
            }
        }
        _ => {}
    }

    Ok(())
}

fn upgrade_set(node: &mut Map<String, Value>, node_index: usize) -> Result<(), String> {
    if let Some(keep_only_set) = node.remove("keepOnlySet") {
        let keep_only_set = keep_only_set.as_bool().ok_or("keepOnlySet 必须是布尔值")?;

        if !node.contains_key("includeOtherFields") {
            node.insert("includeOtherFields".into(), json!(!keep_only_set));
        }
    }

    let has_values = node.contains_key("values");
    let has_assignments = node.contains_key("assignments");

    if has_values && has_assignments {
        return Err("旧版 values 与新版 assignments 不能同时存在".into());
    }

    if !has_values {
        return Ok(());
    }

    if node.get("mode").and_then(Value::as_str) == Some("raw") {
        return Err("raw 模式不能同时包含旧版 values".into());
    }

    let values = node.remove("values").unwrap();
    let mut assignments = Vec::new();

    let append_row = |assignments: &mut Vec<Value>,
                      row: &Value,
                      fallback_type: Option<&str>,
                      row_index: usize|
     -> Result<(), String> {
        let row = row
            .as_object()
            .ok_or_else(|| format!("第 {row_index} 个字段必须是对象"))?;

        let name = row
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(|| format!("第 {row_index} 个字段缺少有效 name"))?;

        let field_type = row
            .get("type")
            .and_then(Value::as_str)
            .or(fallback_type)
            .unwrap_or("string");

        if !matches!(
            field_type,
            "string" | "number" | "boolean" | "array" | "object" | "json" | "auto"
        ) {
            return Err(format!("不支持的 Set 字段类型：{field_type}"));
        }

        let value = row.get("value").cloned().unwrap_or(Value::Null);

        assignments.push(json!({
            "id": format!("import-set-{node_index}-{}",assignments.len()),
            "name": name,
            "value": value,
            "type": field_type,
        }));

        Ok(())
    };

    if let Some(rows) = values.as_array() {
        for (index, row) in rows.iter().enumerate() {
            append_row(&mut assignments, row, None, index)?;
        }
    } else if let Some(groups) = values.as_object() {
        let mut keys = groups.keys().collect::<Vec<_>>();
        keys.sort_by_key(|k| k.as_str() != "string");
        for field_type in keys {
            let rows = &groups[field_type];
            let field_type = field_type.strip_suffix("Value").unwrap_or(field_type);

            if !matches!(
                field_type,
                "string" | "number" | "boolean" | "array" | "object" | "json"
            ) {
                return Err(format!("不支持的 Set.values 分组：{field_type}"));
            }

            let rows = rows
                .as_array()
                .ok_or_else(|| format!("Set.values.{field_type} 必须是数组"))?;

            for (index, row) in rows.iter().enumerate() {
                append_row(&mut assignments, row, Some(field_type), index)?;
            }
        }
    } else {
        return Err("Set.values 必须是数组或按类型分组的对象".into());
    }

    node.entry("mode").or_insert(json!("manual"));
    node.insert("assignments".into(), json!({ "assignments": assignments }));
    node.entry("includeOtherFields").or_insert(json!(true));

    Ok(())
}

fn upgrade_if(node: &mut Map<String, Value>) -> Result<(), String> {
    if !node.contains_key("conditions") {
        return Ok(());
    }

    let combine_operation = node.remove("combineOperation");
    let case_sensitive = node.remove("caseSensitive");
    let loose_type_validation = node.remove("looseTypeValidation");

    let mut conditions = node.remove("conditions").unwrap();
    let conditions_map = conditions
        .as_object_mut()
        .ok_or("IF.conditions 必须是对象")?;

    let has_current_rules = conditions_map
        .get("conditions")
        .map(Value::is_array)
        .unwrap_or(false);

    let legacy_types = ["number", "string", "boolean"];
    if let Some(key) = conditions_map.keys().find(|key| {
        !matches!(
            key.as_str(),
            "number" | "string" | "boolean" | "conditions" | "options" | "combinator"
        )
    }) {
        return Err(format!("不支持的 IF 类型 {key}"));
    }
    let has_legacy_rules = legacy_types
        .iter()
        .any(|kind| conditions_map.get(*kind).is_some());

    if has_current_rules && has_legacy_rules {
        return Err("新版 conditions.conditions 与旧版分类条件不能同时存在".into());
    }

    let mut combinator = match conditions_map.get("combinator") {
        None => None,
        Some(value) => Some(map_combinator(
            value.as_str().ok_or("combinator 必须是字符串")?,
        )?),
    };

    if let Some(value) = combine_operation {
        let legacy_combinator =
            map_combinator(value.as_str().ok_or("combineOperation 必须是字符串")?)?;

        if let Some(current) = combinator
            && current != legacy_combinator
        {
            return Err("combinator 与 combineOperation 配置冲突".into());
        }

        combinator = Some(legacy_combinator);
    }

    if !has_legacy_rules {
        if let Some(combinator) = combinator {
            conditions_map.insert("combinator".into(), json!(combinator));
        }

        if let Some(case_sensitive) = case_sensitive {
            if !case_sensitive.is_boolean() {
                return Err("caseSensitive 必须是布尔值".into());
            }

            let options = ensure_options_object(conditions_map)?;
            options.insert("caseSensitive".into(), case_sensitive);
        }

        if let Some(loose) = loose_type_validation {
            if !loose.is_boolean() {
                return Err("looseTypeValidation 必须是布尔值".into());
            }

            let options = ensure_options_object(conditions_map)?;
            options.insert(
                "typeValidation".into(),
                json!(if loose == true { "loose" } else { "strict" }),
            );
        }

        node.insert("conditions".into(), conditions);
        return Ok(());
    }

    let mut rules = Vec::new();

    for field_type in legacy_types {
        let Some(group) = conditions_map.remove(field_type) else {
            continue;
        };

        let rows = group
            .as_array()
            .ok_or_else(|| format!("IF.conditions.{field_type} 必须是数组"))?;

        for (index, rule) in rows.iter().enumerate() {
            let rule = rule
                .as_object()
                .ok_or_else(|| format!("IF.conditions.{field_type}[{index}] 必须是对象"))?;

            let legacy_operation = rule
                .get("operation")
                .and_then(Value::as_str)
                .unwrap_or("equal");

            let operation = map_if_operation(field_type, legacy_operation)?;
            let left_value = rule.get("value1").cloned().unwrap_or(Value::Null);
            let right_value = rule.get("value2").cloned().unwrap_or(Value::Null);

            rules.push(json!({
                "id": format!("import-if-{field_type}-{index}"),
                "leftValue": left_value,
                "rightValue": right_value,
                "operator": {
                    "type": field_type,
                    "operation": operation,
                },
            }));
        }
    }

    let mut options = match conditions_map.remove("options") {
        None => Map::new(),
        Some(Value::Object(options)) => options,
        Some(_) => return Err("IF.conditions.options 必须是对象".into()),
    };

    if let Some(case_sensitive) = case_sensitive {
        if !case_sensitive.is_boolean() {
            return Err("caseSensitive 必须是布尔值".into());
        }
        options.insert("caseSensitive".into(), case_sensitive);
    }

    if let Some(loose) = loose_type_validation {
        if !loose.is_boolean() {
            return Err("looseTypeValidation 必须是布尔值".into());
        }

        options.insert(
            "typeValidation".into(),
            json!(if loose == true { "loose" } else { "strict" }),
        );
    } else if !options.contains_key("typeValidation") {
        options.insert("typeValidation".into(), json!("loose"));
    }

    options.entry("version").or_insert(json!(2));

    conditions_map.insert("options".into(), Value::Object(options));
    conditions_map.insert("conditions".into(), json!(rules));
    conditions_map.insert("combinator".into(), json!(combinator.unwrap_or("and")));

    node.insert("conditions".into(), conditions);

    Ok(())
}

fn ensure_options_object(
    conditions: &mut Map<String, Value>,
) -> Result<&mut Map<String, Value>, String> {
    let options = conditions.entry("options").or_insert_with(|| json!({}));

    options
        .as_object_mut()
        .ok_or_else(|| "IF.conditions.options 必须是对象".to_string())
}

fn map_combinator(value: &str) -> Result<&'static str, String> {
    match value {
        "and" | "all" | "allConditions" => Ok("and"),
        "or" | "any" | "anyCondition" => Ok("or"),
        other => Err(format!("不支持的条件组合方式：{other}")),
    }
}

fn map_if_operation(field_type: &str, operation: &str) -> Result<&'static str, String> {
    let mapped = match (field_type, operation) {
        (_, "equal" | "equals") => "equals",
        (_, "notEqual" | "notEquals") => "notEquals",
        (_, "isEmpty" | "empty") => "empty",
        (_, "isNotEmpty" | "notEmpty") => "notEmpty",
        (_, "exists") => "exists",
        (_, "notExists") => "notExists",

        ("string", "contains") => "contains",
        ("string", "notContains") => "notContains",
        ("string", "startsWith") => "startsWith",
        ("string", "endsWith") => "endsWith",

        ("number", "smaller" | "lt") => "lt",
        ("number", "smallerEqual" | "lte") => "lte",
        ("number", "larger" | "gt") => "gt",
        ("number", "largerEqual" | "gte") => "gte",

        ("boolean", "true") => "true",
        ("boolean", "false") => "false",

        _ => {
            return Err(format!(
                "不支持自动升级的 IF 条件：{field_type}.{operation}"
            ));
        }
    };

    Ok(mapped)
}

fn remove_sticky_notes(flow: &mut Value, warnings: &mut Vec<String>) {
    let mut removed = HashSet::new();
    let mut count = 0usize;

    if let Some(nodes) = flow.get_mut("nodes").and_then(Value::as_array_mut) {
        for node in nodes.iter() {
            let is_sticky = node
                .get("type")
                .and_then(Value::as_str)
                .map(|node_type| node_type == STICKY_TYPE)
                .unwrap_or(false);

            if is_sticky {
                count += 1;
                if let Some(name) = node.get("name").and_then(Value::as_str) {
                    removed.insert(name.to_string());
                }
            }
        }

        nodes.retain(|node| {
            node.get("type")
                .and_then(Value::as_str)
                .map(|node_type| node_type != STICKY_TYPE)
                .unwrap_or(true)
        });
    }

    if let Some(connections) = flow.get_mut("connections").and_then(Value::as_object_mut) {
        for name in &removed {
            connections.remove(name);
        }

        for ports in connections.values_mut() {
            let Some(main) = ports.get_mut("main").and_then(Value::as_array_mut) else {
                continue;
            };

            for edges in main.iter_mut() {
                let Some(edges) = edges.as_array_mut() else {
                    continue;
                };

                edges.retain(|edge| {
                    edge.get("node")
                        .and_then(Value::as_str)
                        .map(|target| !removed.contains(target))
                        .unwrap_or(true)
                });
            }
        }
    }

    if count > 0 {
        warnings.push(format!("已排除 {count} 个 stickyNote 注释节点"));
    }
}

fn strip_read_only_fields(flow: &mut Value) {
    let Some(root) = flow.as_object_mut() else {
        return;
    };

    root.retain(|key, _| {
        matches!(
            key.as_str(),
            "name" | "nodes" | "settings" | "connections" | "description" | "nodeGroups"
        )
    });
    root.entry("connections").or_insert(json!({}));
    root.entry("settings").or_insert(json!({}));
    if root
        .get("name")
        .and_then(Value::as_str)
        .is_none_or(|s| s.trim().is_empty())
    {
        root.insert("name".into(), json!("导入的工作流"));
    }
    if let Some(nodes) = root.get_mut("nodes").and_then(Value::as_array_mut) {
        for node in nodes {
            if let Some(node) = node.as_object_mut() {
                node.remove("webhookId");
            }
        }
    }
}

fn sanitize_credentials(flow: &mut Value, warnings: &mut Vec<String>) {
    let Some(nodes) = flow.get_mut("nodes").and_then(Value::as_array_mut) else {
        return;
    };

    for node in nodes {
        let Some(node_map) = node.as_object_mut() else {
            continue;
        };

        let node_name = node_map
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("未命名节点")
            .to_string();

        let node_type = node_map
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let database = match node_type {
            "n8n-nodes-base.postgres" => Some("postgres"),
            "n8n-nodes-base.mySql" => Some("mySql"),
            _ => None,
        };
        if node_type == "n8n-nodes-base.executeWorkflow"
            && node_map
                .get("parameters")
                .is_none_or(|p| p["source"] != "parameter")
        {
            warnings.push(format!("{node_name} · 请在运行前核对目标子工作流 ID"));
        }
        if node_map.remove("credentials").is_some() || database.is_some() {
            warnings.push(format!(
                "{node_name} · 外部凭据不随工作流导入，请重新选择本机凭据"
            ));
        }
        if let Some(kind) = database {
            node_map.insert(
                "credentials".to_owned(),
                json!({(kind):{"id":"preview-only"}}),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Json;

    #[test]
    fn upgrades_legacy_set_values() {
        let mut flow = json!({
            "nodes": [{
                "name": "Set",
                "type": SET_TYPE,
                "parameters": {
                    "values": {
                        "string": [{ "name": "a", "value": "x" }],
                        "number": [{ "name": "n", "value": "2" }]
                    },
                    "keepOnlySet": true
                }
            }],
            "connections": {}
        });

        upgrade(&mut flow).unwrap();

        let parameters = &flow["nodes"][0]["parameters"];
        let assignments = &parameters["assignments"]["assignments"];

        assert_eq!(assignments[0]["name"], "a");
        assert_eq!(assignments[0]["type"], "string");
        assert_eq!(assignments[0]["value"], "x");
        assert_eq!(assignments[1]["type"], "number");
        assert_eq!(parameters["includeOtherFields"], false);
        assert!(parameters.get("values").is_none());
        assert!(parameters.get("keepOnlySet").is_none());
    }

    #[test]
    fn legacy_set_without_keep_only_keeps_other_fields() {
        let mut flow = json!({
            "nodes": [{
                "name": "Set",
                "type": SET_TYPE,
                "parameters": {
                    "values": {
                        "string": [{ "name": "a", "value": "x" }]
                    }
                }
            }]
        });

        upgrade(&mut flow).unwrap();

        assert_eq!(flow["nodes"][0]["parameters"]["includeOtherFields"], true);
    }

    #[test]
    fn upgrades_legacy_if_conditions() {
        let mut flow = json!({
            "nodes": [{
                "name": "If",
                "type": IF_TYPE,
                "parameters": {
                    "combineOperation": "any",
                    "conditions": {
                        "number": [{
                            "value1": "={{ $json.age }}",
                            "value2": 18,
                            "operation": "smaller"
                        }],
                        "string": [{
                            "value1": "={{ $json.name }}",
                            "value2": "admin",
                            "operation": "contains"
                        }]
                    }
                }
            }]
        });

        upgrade(&mut flow).unwrap();

        let conditions = &flow["nodes"][0]["parameters"]["conditions"];
        assert_eq!(conditions["combinator"], "or");
        assert_eq!(conditions["options"]["typeValidation"], "loose");
        assert_eq!(conditions["conditions"][0]["operator"]["type"], "number");
        assert_eq!(conditions["conditions"][0]["operator"]["operation"], "lt");
        assert_eq!(conditions["conditions"][0]["leftValue"], "={{ $json.age }}");
        assert_eq!(
            conditions["conditions"][1]["operator"]["operation"],
            "contains"
        );
    }

    #[test]
    fn rejects_unsupported_if_operation() {
        let mut flow = json!({
            "nodes": [{
                "name": "If",
                "type": IF_TYPE,
                "parameters": {
                    "conditions": {
                        "string": [{
                            "value1": "a",
                            "value2": "b",
                            "operation": "regex"
                        }]
                    }
                }
            }]
        });

        assert!(upgrade(&mut flow).is_err());
    }

    #[test]
    fn rejects_prototype_pollution_keys() {
        let mut flow = json!({
            "nodes": [],
            "connections": {},
            "__proto__": { "polluted": true }
        });

        assert!(upgrade(&mut flow).is_err());
    }

    #[tokio::test]
    async fn preview_normalizes_data_array_and_sanitizes_credentials() {
        let input = json!({
            "data": [{
                "id": "workflow-id",
                "name": "demo",
                "nodes": [
                    {
                        "id": "node-1",
                        "name": "Set",
                        "type": SET_TYPE,
                        "credentials": {
                            "httpBasicAuth": {
                                "id": "secret-credential-id",
                                "name": "测试凭据"
                            }
                        },
                        "parameters": {
                            "values": {
                                "string": [{ "name": "a", "value": "x" }]
                            }
                        }
                    },
                    {
                        "name": "注释",
                        "type": STICKY_TYPE,
                        "parameters": {}
                    }
                ],
                "connections": {
                    "Set": {
                        "main": [[{
                            "node": "注释",
                            "type": "main",
                            "index": 0
                        }]]
                    }
                }
            }]
        });

        let response = preview(Json(input)).await.0;
        let item = &response["data"][0];
        let workflow = &item["workflow"];

        assert!(workflow.get("id").is_none());
        assert_eq!(workflow["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(workflow["nodes"][0]["name"], "Set");

        let credential = &workflow["nodes"][0]["credentials"]["httpBasicAuth"];
        assert!(credential["id"].is_null());
        assert!(credential.is_null());
        assert!(
            item["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|warning| warning.as_str().unwrap().contains("重新选择"))
        );
        assert!(
            item["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|warning| warning.as_str().unwrap().contains("stickyNote"))
        );
    }

    #[tokio::test]
    async fn preview_accepts_cli_array() {
        let input = json!([
            {
                "name": "one",
                "nodes": [{
                    "name": "Set",
                    "type": SET_TYPE,
                    "parameters": {
                        "assignments": {
                            "assignments": [{
                                "name": "a",
                                "value": "1",
                                "type": "string"
                            }]
                        }
                    }
                }],
                "connections": {}
            }
        ]);

        let response = preview(Json(input)).await.0;
        assert_eq!(response["data"].as_array().unwrap().len(), 1);
        assert!(response["data"][0]["workflow"].is_object());
    }

    /// 同一批里有一个坏文档（节点缺 name）时，要给出逐条错误，而不是整批 panic。
    #[tokio::test]
    async fn preview_reports_nodes_without_a_name_instead_of_panicking() {
        let input = json!({
            "data": [
                {
                    "name": "good",
                    "nodes": [{
                        "name": "Set",
                        "type": SET_TYPE,
                        "parameters": {"assignments": {"assignments": [
                            {"name": "a", "value": "1", "type": "string"}
                        ]}}
                    }],
                    "connections": {}
                },
                {
                    "name": "bad",
                    "nodes": [{"type": SET_TYPE, "parameters": {}}],
                    "connections": {}
                }
            ]
        });

        let response = preview(Json(input)).await.0;
        let items = response["data"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert!(items[0]["errors"].as_array().unwrap().is_empty());
        let errors = items[1]["errors"].as_array().unwrap();
        assert!(!errors.is_empty());
        assert!(
            errors.iter().any(|e| e.as_str().unwrap().contains("name")),
            "{errors:?}"
        );
    }
}
