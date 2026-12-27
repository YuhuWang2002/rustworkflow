use super::*;

fn graph() -> Value {
    json!({
        "id":"flow-1","name":"Branch",
        "nodes":[
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            {"name":"Lower","type":"n8n-nodes-base.noOp","position":[200,200]},
            {"name":"Upper","type":"n8n-nodes-base.noOp","position":[200,0]},
            {"name":"End","type":"n8n-nodes-base.noOp"}
        ],
        "connections":{
            "Start":{"main":[[
                {"node":"Lower","type":"main","index":0},
                {"node":"Upper","type":"main","index":0}
            ]]},
            "Upper":{"main":[[{"node":"End","type":"main","index":0}]]},
            "Lower":{"main":[[{"node":"End","type":"main","index":0}]]}
        }
    })
}

fn postgres() -> Value {
    json!({
        "name":"End","type":"n8n-nodes-base.postgres",
        "credentials":{"postgres":{"id":"db"}},
        "parameters":{"operation":"executeQuery","query":"SELECT $1::int",
            "options":{"queryReplacement":"={{$json.id}}"}}
    })
}

#[tokio::test]
async fn concurrent_paths_keep_separate_run_indices_and_provenance() {
    let mut flow = graph();
    flow["nodes"][2]["executeOnce"] = json!(true);
    let result = run(
        &flow,
        "Start",
        &[json!({"x":1}), json!({"x":2})],
        &HashMap::new(),
        "42",
    )
    .await;
    assert!(result.get("error").is_none());
    assert_eq!(result["lastNodeExecuted"], "End");
    let runs = &result["runData"]["End"];
    assert_eq!(runs[0]["source"][0]["previousNode"], "Upper");
    assert_eq!(runs[0]["executionIndex"], 2);
    assert_eq!(runs[0]["data"]["main"][0].as_array().unwrap().len(), 1);
    assert_eq!(runs[1]["source"][0]["previousNode"], "Lower");
    assert_eq!(runs[1]["executionIndex"], 4);
    assert_eq!(
        runs[1]["data"]["main"][0][1],
        json!({"json":{"x":2},"pairedItem":{"item":1}})
    );
    flow["settings"] = json!({"executionOrder":"v0"});
    let result = run(&flow, "Start", &[json!({})], &HashMap::new(), "43").await;
    assert_eq!(
        result["runData"]["End"][0]["source"][0]["previousNode"],
        "Lower"
    );
    assert_eq!(result["runData"]["End"][0]["executionIndex"], 3);
}

#[tokio::test]
async fn fail_fast_keeps_completed_runs_and_records_failing_node() {
    let mut flow = graph();
    flow["nodes"][3] = postgres();
    let result = run(&flow, "Start", &[json!({"id":1})], &HashMap::new(), "42").await;
    assert_eq!(result["runData"]["Upper"][0]["executionStatus"], "success");
    assert_eq!(result["runData"]["End"][0]["executionStatus"], "error");
    assert!(result["runData"].get("Lower").is_none());
    assert_eq!(result["error"]["node"]["name"], "End");
    assert_eq!(result["error"]["message"], "Postgres credential not found");
    assert_eq!(result["runData"]["End"][0]["error"], result["error"]);
}

#[tokio::test]
async fn disabled_sql_passes_through_without_credentials() {
    let mut flow = graph();
    flow["nodes"][3] = json!({"name":"End","type":"n8n-nodes-base.postgres","disabled":true});
    let result = run(&flow, "Start", &[json!({"id":1})], &HashMap::new(), "1").await;
    assert_eq!(
        result["runData"]["End"][1]["data"]["main"][0][0]["json"],
        json!({"id":1})
    );
}

#[test]
fn rejects_cycles_dangling_links_duplicates_and_unknown_operations() {
    let mut flow = graph();
    flow["connections"]["End"] = json!({"main":[[{"node":"Lower","type":"main","index":0}]]});
    assert!(validate(&flow).unwrap_err().contains("cycle"));
    flow["connections"]["End"]["main"][0][0]["node"] = json!("missing");
    assert!(validate(&flow).is_err());
    let mut flow = graph();
    flow["nodes"][1]["name"] = json!("Upper");
    assert!(validate(&flow).is_err());
    let mut flow = graph();
    flow["nodes"][3]["type"] = json!("n8n-nodes-base.code");
    assert!(validate(&flow).is_err());
    flow["nodes"][3] = postgres();
    flow["nodes"][3]["parameters"]["operation"] = json!("insert");
    assert!(validate(&flow).is_err());
}

#[test]
fn rejects_path_explosion_before_work_starts() {
    let mut flow = json!({"nodes":[],"connections":{}});
    for i in 0..16 {
        flow["nodes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":i.to_string(),"type":"n8n-nodes-base.noOp"}));
        if i < 14 {
            flow["connections"][i.to_string()] = json!({"main":[[
                {"type":"main","index":0,"node":(i+1).to_string()},
                {"type":"main","index":0,"node":(i+2).to_string()}
            ]]});
        }
    }
    assert!(validate(&flow).unwrap_err().contains("512"));
}

#[test]
fn supports_sql_only_but_no_direct_sql_interpolation() {
    let mut flow = json!({"nodes":[postgres()],"connections":{}});
    validate(&flow).unwrap();
    flow["nodes"][0]["parameters"]["query"] = json!("=SELECT '{{ $json.payload }}'");
    assert!(validate(&flow).is_err());
}

#[test]
fn prepared_values_preserve_types_punctuation_and_null_positions() {
    let ctx = Context {
        broker: &crate::tasks::Broker::for_tests(),
        workflow: &graph(),
        credentials: &HashMap::new(),
        execution_id: "77",
        workflows: &crate::engine::NoWorkflows,
        depth: 0,
        lineage: None,
    };
    let input = json!({"body":{"ids":[7],"user.name":"O'Reilly, '); DROP TABLE example; --"},"备注":"","flag":true});
    let params = params::Parameters::parse(&json!(
        "={{ [$json.body.ids[0], $json.body['user.name'], $json.missing ?? null, $json.备注, $json.flag, $itemIndex, $execution.id, $workflow.id, $workflow.name, null, \"a,b\"] }}"
    )).unwrap();
    let values = params.bind(&ctx, &[&input], true).unwrap();
    assert_eq!(
        json!(values),
        json!([[
            7,
            "O'Reilly, '); DROP TABLE example; --",
            null,
            null,
            true,
            0,
            "77",
            "flow-1",
            "Branch",
            null,
            "a,b"
        ]])
    );
    for variant in [
        json!("={{$json.flag}}, {{ $json.body.ids[0] }}"),
        json!(["={{ $json.flag }}", "={{ $json.body.ids[0] }}"]),
        json!("={{ [$json.flag, $json.body.ids[0]] }}"),
    ] {
        let values = params::Parameters::parse(&variant)
            .unwrap()
            .bind(&ctx, &[&input], false)
            .unwrap();
        assert_eq!(json!(values), json!([[true, 7]]));
    }
}

#[test]
fn unsupported_javascript_and_unbalanced_expressions_fail_at_validation() {
    for expr in [
        "={{ $env.PASSWORD }}",
        "={{ process.exit() }}",
        "={{ $json.x() }}",
        "{{ $json.x }",
        "={{ $json.a }}hello{{ $env.SECRET }}",
    ] {
        assert!(params::Parameters::parse(&json!(expr)).is_err(), "{expr}");
    }
}

#[test]
fn manual_example_maps_input_to_two_bound_values_at_both_nodes() {
    let workflow: Value = serde_json::from_str(include_str!("../../examples/manual.json")).unwrap();
    validate(&workflow).unwrap();
    let ctx = Context {
        broker: &crate::tasks::Broker::for_tests(),
        workflow: &workflow,
        credentials: &HashMap::new(),
        execution_id: "1",
        workflows: &crate::engine::NoWorkflows,
        depth: 0,
        lineage: None,
    };
    for node in &workflow["nodes"].as_array().unwrap()[1..] {
        let params =
            params::Parameters::parse(&node["parameters"]["options"]["queryReplacement"]).unwrap();
        let a = json!({"event_id":"A","message":"测试,\n'{{ $json.x }}'"});
        let b = json!({"event_id":"B","message":"second"});
        let bound = params.bind(&ctx, &[&a, &b], false).unwrap();
        assert_eq!(json!(bound), json!([["A", a["message"]], ["B", "second"]]));
    }
}

#[test]
fn guardrails_reject_unsupported_configuration_and_oversized_batches() {
    let mut flow = json!({"nodes":[postgres()],"connections":{}});
    flow["nodes"][0]["credentials"]["postgres"]["password"] = json!("inline");
    assert!(validate(&flow).is_err());
    flow["nodes"][0] = postgres();
    flow["nodes"][0]["parameters"]["options"]["queryBatching"] = json!("bad");
    assert!(validate(&flow).is_err());
    flow["nodes"][0] = postgres();
    // Retry policy is accepted, but only within the documented bounds.
    flow["nodes"][0]["retryOnFail"] = json!(true);
    flow["nodes"][0]["maxTries"] = json!(11);
    assert!(validate(&flow).is_err());
    flow["nodes"][0]["maxTries"] = json!(3);
    flow["nodes"][0]["waitBetweenTries"] = json!(60_001);
    assert!(validate(&flow).is_err());

    let ctx = Context {
        broker: &crate::tasks::Broker::for_tests(),
        workflow: &flow,
        credentials: &HashMap::new(),
        execution_id: "1",
        workflows: &crate::engine::NoWorkflows,
        depth: 0,
        lineage: None,
    };
    let params = params::Parameters::parse(&json!(vec![1; 256])).unwrap();
    assert!(params.bind(&ctx, &vec![&Value::Null; 5000], false).is_err());
    assert!(params::Parameters::parse(&json!(vec![0; 257])).is_err());
}

#[tokio::test]
async fn invalid_start_and_non_object_items_never_run_a_node() {
    for (start, items) in [
        ("unknown", vec![json!({})]),
        ("Start", vec![json!(true)]),
        ("Start", vec![]),
    ] {
        let result = run(&graph(), start, &items, &HashMap::new(), "1").await;
        assert!(result["error"]["message"].is_string());
        assert_eq!(result["runData"], json!({}));
    }
}

#[tokio::test]
async fn explicit_credential_ids_never_fall_back_to_names() {
    let mut node = postgres();
    node["credentials"]["postgres"] = json!({"id":"deleted","name":"valid"});
    assert_eq!(credential_ref(&node).unwrap(), ("deleted", true));
    let workflow = json!({"nodes":[node],"connections":{}});
    let credentials = HashMap::from([
        (("postgres", "valid".to_owned(), false), json!({})),
        (("postgres", "deleted".to_owned(), false), json!({})),
    ]);
    let result = run(&workflow, "End", &[json!({})], &credentials, "1").await;
    assert_eq!(result["error"]["message"], "Postgres credential not found");
    node["credentials"]["postgres"] = json!({"name":"valid"});
    assert_eq!(credential_ref(&node).unwrap(), ("valid", false));
    node["credentials"]["postgres"] = json!({"id":42,"name":"valid"});
    assert!(credential_ref(&node).is_err());
}

#[tokio::test]
#[ignore = "Uses PGUSER, PGDATABASE, PGPASSWORD for read-only Postgres queries"]
async fn sql_pairing_and_empty_results_across_two_stages() {
    let mut flow: Value = serde_json::from_str(include_str!("../../examples/manual.json")).unwrap();
    let creds = HashMap::from([(
        ("postgres", "RustFlow Demo".to_owned(), false),
        crate::sqlnode::test_target(),
    )]);
    let input = [
        json!({"event_id":"A-1","message":"hello, '{{ $json.untrusted }}'"}),
        json!({"event_id":"B-2","message":"另一个"}),
    ];
    // Keep both nodes read-only so this test needs no setup or schema privileges.
    flow["nodes"][2]["parameters"]["query"] =
        json!("SELECT $1::text AS event_id, $2::text AS message, $3::int AS pos");
    flow["nodes"][2]["parameters"]["options"]["queryReplacement"] =
        json!("={{ [$json.event_id, $json.message, $itemIndex] }}");
    let result = run(&flow, "Start", &input, &creds, "8").await;
    assert!(result.get("error").is_none(), "{result}");
    for (i, row) in input.iter().enumerate() {
        let item = &result["runData"]["Write"][0]["data"]["main"][0][i];
        assert_eq!(item["pairedItem"]["item"], i);
        assert_eq!(item["json"]["pos"], i);
        assert_eq!(item["json"]["message"], row["message"]);
    }

    flow["nodes"][1]["parameters"]["query"] =
        json!("SELECT $1::text AS event_id, $2::text AS message WHERE false");
    let result = run(&flow, "Start", &input, &creds, "9").await;
    assert!(result.get("error").is_none(), "{result}");
    assert_eq!(result["lastNodeExecuted"], "Read");
    assert!(result["runData"]["Write"].is_null());

    flow["nodes"][1]["alwaysOutputData"] = json!(true);
    let result = run(&flow, "Start", &input, &creds, "10").await;
    assert!(result.get("error").is_none(), "{result}");
    assert_eq!(result["lastNodeExecuted"], "Write");
    assert_eq!(
        result["runData"]["Write"][0]["data"]["main"][0][0]["json"],
        json!({"event_id":null,"message":null,"pos":0})
    );
}

#[test]
fn catalog_is_unique_and_its_defaults_can_be_compiled() {
    let catalog = catalog();
    let mut kinds = std::collections::HashSet::new();
    for spec in catalog["data"].as_array().unwrap() {
        let kind = spec["type"].as_str().unwrap();
        assert!(kinds.insert(kind));
        let mut node = json!({"name":"X","type":kind,"parameters":spec["defaults"]});
        if let Some(key) = spec["credential"].as_str() {
            node["credentials"][key] = json!({"id":"ref"});
        }
        validate(&json!({"nodes":[node],"connections":{}}))
            .unwrap_or_else(|e| panic!("{kind}: {e}"));
    }
}

#[tokio::test]
async fn raw_set_and_typed_nested_assignments() {
    let flow = json!({"nodes":[
        {"name":"A","type":"n8n-nodes-base.set","parameters":{"mode":"raw","jsonOutput":"={{ $json.body }}"}},
        {"name":"B","type":"n8n-nodes-base.set","parameters":{"assignments":{"assignments":[{"name":"x.n","type":"number","value":"={{ $json.amount }}"}]}}}
    ],"connections":{"A":{"main":[[{"type":"main","node":"B","index":0}]]}}});
    let r = run(
        &flow,
        "A",
        &[json!({"body":{"amount":"17"}})],
        &HashMap::new(),
        "42",
    )
    .await;
    assert_eq!(
        r["runData"]["B"][0]["data"]["main"][0][0]["json"],
        json!({"x":{"n":17.0}})
    );
}

#[test]
fn field_bindings_cannot_shift_conditions() {
    assert_eq!(
        params::Parameters::fields(&[json!("={{ [$json.left, $json.right] }}")])
            .unwrap()
            .len(),
        1
    );
}

// A missing SQL credential gives deterministic failures without launching a runner.
fn failing_node(options: Value) -> Value {
    let mut node = postgres();
    node["name"] = json!("Script");
    for (key, value) in options.as_object().unwrap() {
        node[key] = value.clone();
    }
    node
}

#[tokio::test]
async fn retry_on_fail_runs_the_node_until_max_tries_and_stops() {
    let flow = json!({
        "nodes":[
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            failing_node(json!({"retryOnFail":true,"maxTries":3,"waitBetweenTries":0}))
        ],
        "connections":{"Start":{"main":[[{"node":"Script","type":"main","index":0}]]}}
    });
    let result = run(&flow, "Start", &[json!({})], &HashMap::new(), "50").await;
    assert_eq!(result["runData"]["Script"][0]["tries"], 3);
    assert_eq!(result["runData"]["Script"][0]["executionStatus"], "error");
    assert!(!result["error"]["message"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn continue_error_output_feeds_the_second_port_instead_of_failing_the_run() {
    let flow = json!({
        "nodes":[
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            failing_node(json!({"onError":"continueErrorOutput"})),
            {"name":"Handle","type":"n8n-nodes-base.noOp"}
        ],
        "connections":{
            "Start":{"main":[[{"node":"Script","type":"main","index":0}]]},
            "Script":{"main":[null,[{"node":"Handle","type":"main","index":0}]]}
        }
    });
    let result = run(&flow, "Start", &[json!({})], &HashMap::new(), "51").await;
    assert!(result.get("error").is_none(), "{result}");
    assert_eq!(result["lastNodeExecuted"], "Handle");
    assert_eq!(result["runData"]["Script"][0]["executionStatus"], "error");
    assert!(
        result["runData"]["Script"][0]["data"]["main"][0]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let delivered = &result["runData"]["Handle"][0]["data"]["main"][0][0]["json"]["error"];
    assert_eq!(delivered["name"], "NodeOperationError");
    assert!(!delivered["message"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn error_branch_without_policy_is_rejected_at_admission() {
    let flow = json!({
        "nodes":[
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            failing_node(json!({}))
        ],
        "connections":{
            "Start":{"main":[[{"node":"Script","type":"main","index":0}]]},
            "Script":{"main":[[],[{"node":"Start","type":"main","index":0}]]}
        }
    });
    assert!(validate(&flow).is_err_and(|e| e.contains("unsupported output port")));
}

// --- Execute Sub-workflow (n8n-nodes-base.executeWorkflow) -------------------

fn child_flow(input_source: Value, field: &str, kind: &str) -> Value {
    json!({
        "id":"child-1","name":"Child",
        "nodes":[
            {"name":"When Called","type":"n8n-nodes-base.executeWorkflowTrigger",
             "parameters":input_source},
            {"name":"Work","type":"n8n-nodes-base.set","parameters":{"mode":"manual",
             "assignments":{"assignments":[{"name":field,"type":kind,
                "value":format!("={{{{ $json.{field} }}}}")}]}}}
        ],
        "connections":{"When Called":{"main":[[{"node":"Work","type":"main","index":0}]]}}
    })
}

fn parent_of(child: Value, parameters: Value) -> Value {
    let mut node = json!({"name":"Sub","type":"n8n-nodes-base.executeWorkflow",
        "parameters":parameters});
    node["parameters"]["source"] = json!("parameter");
    node["parameters"]["workflowJson"] = child;
    json!({
        "id":"parent-1","name":"Parent",
        "nodes":[
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            node,
            {"name":"After","type":"n8n-nodes-base.noOp"}
        ],
        "connections":{
            "Start":{"main":[[{"node":"Sub","type":"main","index":0}]]},
            "Sub":{"main":[[{"node":"After","type":"main","index":0}]]}
        }
    })
}

#[tokio::test]
async fn sub_workflow_runs_its_trigger_and_returns_the_last_node_output() {
    let flow = parent_of(
        child_flow(json!({"inputSource":"passthrough"}), "n", "number"),
        json!({"mode":"once"}),
    );
    let result = run(&flow, "Start", &[json!({"n":3})], &HashMap::new(), "60").await;
    assert!(result.get("error").is_none(), "{result}");
    let out = &result["runData"]["Sub"][0]["data"]["main"][0];
    assert_eq!(out[0]["json"]["n"], 3);
    assert_eq!(out[0]["metadata"]["subExecution"]["workflowId"], "inline");
    assert_eq!(out[0]["pairedItem"]["item"], 0);
    assert_eq!(result["lastNodeExecuted"], "After");
}

#[tokio::test]
async fn sub_workflow_input_mapping_is_evaluated_per_item() {
    let flow = parent_of(
        child_flow(
            json!({"inputSource":"workflowInputs","workflowInputs":{"values":[
                {"name":"amount","type":"number"}
            ]}}),
            "amount",
            "number",
        ),
        json!({"mode":"once","workflowInputs":{"mappingMode":"defineBelow",
            "value":{"amount":"={{ $json.price }}"}}}),
    );
    let result = run(
        &flow,
        "Start",
        &[json!({"price":10}), json!({"price":20})],
        &HashMap::new(),
        "61",
    )
    .await;
    assert!(result.get("error").is_none(), "{result}");
    let out = result["runData"]["Sub"][0]["data"]["main"][0]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["json"]["amount"].clone())
        .collect::<Vec<_>>();
    assert_eq!(out, vec![json!(10), json!(20)]);
}

#[tokio::test]
async fn sub_workflow_mapping_accepts_the_plain_prefix_form() {
    // n8n 的 `=$json.price`（不带 `{{ }}`）在子流程入参映射里也要生效
    let flow = parent_of(
        child_flow(
            json!({"inputSource":"workflowInputs","workflowInputs":{"values":[
                {"name":"amount","type":"number"}
            ]}}),
            "amount",
            "number",
        ),
        json!({"mode":"once","workflowInputs":{"mappingMode":"defineBelow",
            "value":{"amount":"=$json.price"}}}),
    );
    let result = run(
        &flow,
        "Start",
        &[json!({"price":10}), json!({"price":20})],
        &HashMap::new(),
        "63",
    )
    .await;
    assert!(result.get("error").is_none(), "{result}");
    let out = result["runData"]["Sub"][0]["data"]["main"][0]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["json"]["amount"].clone())
        .collect::<Vec<_>>();
    assert_eq!(out, vec![json!(10), json!(20)]);
}

#[tokio::test]
async fn sub_workflow_each_mode_calls_the_child_once_per_item() {
    let flow = parent_of(
        child_flow(json!({"inputSource":"passthrough"}), "id", "string"),
        json!({"mode":"each"}),
    );
    let result = run(
        &flow,
        "Start",
        &[json!({"id":"a"}), json!({"id":"b"})],
        &HashMap::new(),
        "62",
    )
    .await;
    assert!(result.get("error").is_none(), "{result}");
    let out = result["runData"]["Sub"][0]["data"]["main"][0]
        .as_array()
        .unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(out[1]["json"]["id"], "b");
    assert_eq!(out[1]["pairedItem"]["item"], 1);
}

#[tokio::test]
async fn sub_workflows_need_a_trigger_and_stop_at_the_nesting_limit() {
    let headless = json!({"nodes":[{"name":"Only","type":"n8n-nodes-base.noOp"}],
        "connections":{}});
    let result = run(
        &parent_of(headless, json!({"mode":"once"})),
        "Start",
        &[json!({})],
        &HashMap::new(),
        "63",
    )
    .await;
    assert!(
        result["error"]["message"]
            .as_str()
            .unwrap()
            .contains("executeWorkflowTrigger")
    );

    // Each wrapper adds one level; deeper than MAX_SUBFLOW_DEPTH is refused
    // instead of recursing until the worker dies.
    let wrap = |inner: Value| {
        json!({
            "nodes":[
                {"name":"When Called","type":"n8n-nodes-base.executeWorkflowTrigger",
                 "parameters":{"inputSource":"passthrough"}},
                {"name":"Sub","type":"n8n-nodes-base.executeWorkflow",
                 "parameters":{"source":"parameter","mode":"once","workflowJson":inner}}
            ],
            "connections":{"When Called":{"main":[[{"node":"Sub","type":"main","index":0}]]}}
        })
    };
    let mut nested = child_flow(json!({"inputSource":"passthrough"}), "n", "number");
    for _ in 0..6 {
        nested = wrap(nested);
    }
    let result = run(
        &nested,
        "When Called",
        &[json!({"n":1})],
        &HashMap::new(),
        "64",
    )
    .await;
    assert!(
        result["error"]["message"]
            .as_str()
            .unwrap()
            .contains("nesting"),
        "{result}"
    );

    // Three levels must still run, so the guard is not simply always-on.
    let mut shallow = child_flow(json!({"inputSource":"passthrough"}), "n", "number");
    for _ in 0..3 {
        shallow = wrap(shallow);
    }
    let result = run(
        &shallow,
        "When Called",
        &[json!({"n":7})],
        &HashMap::new(),
        "65",
    )
    .await;
    assert!(result.get("error").is_none(), "{result}");
    assert_eq!(
        result["runData"]["Sub"][0]["data"]["main"][0][0]["json"]["n"],
        7
    );
}

#[tokio::test]
async fn successful_node_leaves_error_output_empty() {
    let mut flow = graph();
    flow["nodes"][1]["onError"] = json!("continueErrorOutput");
    flow["connections"]["Lower"]["main"]
        .as_array_mut()
        .unwrap()
        .push(json!([{"node":"Upper","type":"main","index":0}]));
    let result = run(&flow, "Start", &[json!({"x":3})], &HashMap::new(), "80").await;
    assert!(result.get("error").is_none(), "{result}");
    assert_eq!(result["runData"]["Upper"].as_array().unwrap().len(), 1);
    assert_eq!(result["runData"]["Lower"][0]["data"]["main"][1], json!([]));
    assert_eq!(result["runData"]["End"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn regular_continuation_preserves_the_input_batch() {
    for flag in [
        json!({"continueOnFail":true}),
        json!({"onError":"continueRegularOutput"}),
    ] {
        let flow = json!({
            "nodes":[{"name":"Start","type":"n8n-nodes-base.manualTrigger"},failing_node(flag),
                     {"name":"Next","type":"n8n-nodes-base.noOp"}],
            "connections":{"Start":{"main":[[{"node":"Script","type":"main","index":0}]]},
                     "Script":{"main":[[{"node":"Next","type":"main","index":0}]]}}
        });
        let result = run(
            &flow,
            "Start",
            &[json!({"a":1}), json!({"a":2})],
            &HashMap::new(),
            "81",
        )
        .await;
        assert!(result.get("error").is_none(), "{result}");
        assert_eq!(
            result["runData"]["Next"][0]["data"]["main"][0][1]["json"],
            json!({"a":2})
        );
    }
}

#[tokio::test]
async fn each_mode_binds_original_index_and_preserves_explicit_mapping() {
    let child = child_flow(json!({"inputSource":"passthrough"}), "index", "number");
    let mut flow = parent_of(
        child,
        json!({"mode":"each","workflowInputs":{"value":{"index":"={{ $itemIndex }}"}}}),
    );
    let rows = [json!({"a":21}), json!({"a":22})];
    let result = run(&flow, "Start", &rows, &HashMap::new(), "82").await;
    assert!(result.get("error").is_none(), "{result}");
    let out = &result["runData"]["After"][0]["data"]["main"][0];
    assert_eq!(out[0]["json"]["index"], 0);
    assert_eq!(out[1]["json"]["index"], 1);
    flow["nodes"][1]["parameters"]["options"] = json!({"waitForSubWorkflow":false});
    let result = run(&flow, "Start", &rows, &HashMap::new(), "83").await;
    assert_eq!(
        result["runData"]["After"][0]["data"]["main"][0][1]["json"],
        rows[1]
    );
    flow["nodes"][1]["parameters"]["workflowInputs"]["value"] = json!([]);
    assert!(validate(&flow).is_err());
}

fn bind_expr(
    flow: &Value,
    foo: &crate::tasks::Broker,
    input: &Value,
    expr: &str,
) -> Result<Vec<Vec<Value>>, String> {
    let ctx = Context {
        broker: foo,
        workflow: flow,
        credentials: &HashMap::new(),
        execution_id: "90",
        workflows: &crate::engine::NoWorkflows,
        depth: 0,
        lineage: None,
    };
    params::Parameters::parse(&json!(expr))
        .map_err(|e| e.to_string())?
        .bind(&ctx, &[input], false)
}

/// Field mode bind: no `[...]` SQL-list expansion, so array literals survive.
fn bind_field_expr(
    flow: &Value,
    foo: &crate::tasks::Broker,
    input: &Value,
    expr: &str,
) -> Result<Vec<Vec<Value>>, String> {
    let ctx = Context {
        broker: foo,
        workflow: flow,
        credentials: &HashMap::new(),
        execution_id: "91",
        workflows: &crate::engine::NoWorkflows,
        depth: 0,
        lineage: None,
    };
    params::Parameters::fields(&[json!(expr)])
        .map_err(|e| e.to_string())?
        .bind(&ctx, &[input], false)
}

#[tokio::test]
async fn missing_fields_fail_loudly_while_explicit_null_binds() {
    let flow = graph();
    let broker = crate::tasks::Broker::for_tests();
    let input = json!({"id":7,"nul":null,"rows":[{"sku":"a"}]});
    let bind = |e: &str| bind_expr(&flow, &broker, &input, e);

    let error = bind("={{ $json.absent }}").unwrap_err();
    assert!(error.contains("$json.absent"), "{error}");
    let deep = bind("={{ $json.body.name }}").unwrap_err();
    assert!(deep.contains("$json.body"), "{deep}");
    let miss = bind("={{ $json.rows[4] }}").unwrap_err();
    assert!(miss.contains("$json.rows[4]"), "{miss}");

    assert_eq!(
        bind("={{ $json.absent ?? 'dft' }}").unwrap(),
        [[json!("dft")]]
    );
    assert_eq!(bind("={{ $json.nul }}").unwrap(), [[Value::Null]]);
    assert_eq!(
        bind("={{ $json.absent?.deep ?? null }}").unwrap(),
        [[Value::Null]]
    );
    // 字面量内部按 JS 语义降级：数组里的 undefined → null，对象里的键整条丢掉。
    // 这样 n8n 那种 `alwaysOutputData` 产出的空 item 交给参数数组时不会炸。
    let field = |e: &str| bind_field_expr(&flow, &broker, &input, e);
    assert_eq!(
        field("={{ [$json.absent, $json.id] }}").unwrap(),
        [[json!([null, 7])]]
    );
    assert_eq!(
        field("={{ {a: $json.absent, b: $json.id} }}").unwrap(),
        [[json!({"b":7})]]
    );
    // 参数整体就是未定义值时仍然要报错：拼写错误不能被吞掉。
    assert!(field("={{ $json.absent }}").is_err());
    assert!(bind("={{ $json.absent }}").is_err());
}

#[tokio::test]
async fn lambdas_and_collection_methods_evaluate() {
    let flow = graph();
    let broker = crate::tasks::Broker::for_tests();
    let input = json!({"rows":[{"sku":"a","qty":2},{"sku":"b","qty":0}]});
    let bind = |e: &str| bind_expr(&flow, &broker, &input, e).unwrap();

    assert_eq!(
        bind("={{ $json.rows.filter(r => r.qty > 1).map(r => r.sku).join('-') }}"),
        [[json!("a")]]
    );
    assert_eq!(
        bind("={{ $json.rows.map((r, i) => i + ':' + r.sku).join(',') }}"),
        [[json!("0:a,1:b")]]
    );
    assert_eq!(
        bind("={{ $json.rows.reduce((acc, r) => acc + r.qty, 0) }}"),
        [[json!(2)]]
    );
    assert_eq!(
        bind("={{ $json.rows.some(r => r.qty > 1) }}"),
        [[json!(true)]]
    );
    assert_eq!(
        bind("={{ $json.rows.every(r => r.qty > 1) }}"),
        [[json!(false)]]
    );
    assert_eq!(
        bind("={{ $json.rows.find(r => r.sku === 'b').qty }}"),
        [[json!(0)]]
    );
    assert!(
        bind_expr(
            &flow,
            &broker,
            &input,
            "={{ $json.rows.find(r => r.sku === 'z') }}"
        )
        .is_err()
    );
}

#[tokio::test]
async fn now_and_today_expose_dates() {
    let flow = graph();
    let broker = crate::tasks::Broker::for_tests();
    let input = json!({});
    let bind = |e: &str| bind_expr(&flow, &broker, &input, e).unwrap()[0][0].clone();

    let day = bind("={{ $now.toFormat('yyyy-MM-dd') }}");
    assert_eq!(day.as_str().unwrap().len(), 10, "{day}");
    let iso = bind("={{ $now.toISOString() }}");
    let iso = iso.as_str().unwrap();
    assert!(iso.contains('T') && iso.ends_with('Z'), "{iso}");
    assert_eq!(bind("={{ $today }}").as_str().unwrap().len(), 10);
    assert!(bind("={{ $now.toUnix() }}").as_i64().unwrap() > 1_700_000_000);
    assert_eq!(
        bind("={{ $now.plus(1, 'days').toUnix() - $now.toUnix() }}"),
        json!(86400)
    );
    assert_eq!(bind("={{ $now.year >= 2024 }}"), json!(true));
}

#[tokio::test]
async fn environment_variables_need_an_explicit_allowlist() {
    let flow = graph();
    let broker = crate::tasks::Broker::for_tests();
    let input = json!({});
    let error = bind_expr(&flow, &broker, &input, "={{ $env.RF_TEST_DENIED_VAR }}").unwrap_err();
    assert!(error.contains("未放行"), "{error}");
    let secret = bind_expr(&flow, &broker, &input, "={{ $env.DB_PASSWORD }}").unwrap_err();
    assert!(secret.contains("策略"), "{secret}");

    // SAFETY: the variable is unique to this test and only read through $env.
    unsafe { std::env::set_var("RUSTFLOW_EXPR_ENV_ALLOW", "RF_TEST_ONLY_VAR") };
    unsafe { std::env::set_var("RF_TEST_ONLY_VAR", "hello") };
    let ok = bind_expr(&flow, &broker, &input, "={{ $env.RF_TEST_ONLY_VAR }}").unwrap();
    assert_eq!(ok, [[json!("hello")]]);
    unsafe { std::env::remove_var("RUSTFLOW_EXPR_ENV_ALLOW") };
    unsafe { std::env::remove_var("RF_TEST_ONLY_VAR") };
}

#[tokio::test]
async fn undefined_is_falsy_but_binding_still_fails() {
    let flow = graph();
    let broker = crate::tasks::Broker::for_tests();
    let input = json!({"id":"x","nul":null});
    let bind = |e: &str| bind_expr(&flow, &broker, &input, e);

    assert_eq!(
        bind("={{ $json.absent || 'alt' }}").unwrap(),
        [[json!("alt")]]
    );
    assert_eq!(bind("={{ $json.absent ? 1 : 2 }}").unwrap(), [[json!(2)]]);
    assert_eq!(bind("={{ !$json.absent }}").unwrap(), [[json!(true)]]);
    assert_eq!(
        bind("={{ $json.absent == null }}").unwrap(),
        [[json!(true)]]
    );
    assert_eq!(
        bind("={{ $json.absent === null }}").unwrap(),
        [[json!(false)]]
    );
    assert_eq!(bind("={{ $json.nul == null }}").unwrap(), [[json!(true)]]);
    // `&&` 返回未定义本身，绑定点照旧报错，不会被悄悄写成 NULL
    let error = bind("={{ $json.absent && 'x' }}").unwrap_err();
    assert!(error.contains("$json.absent"), "{error}");
}

#[tokio::test]
async fn jmespath_if_and_spread_extend_the_language() {
    let flow = graph();
    let broker = crate::tasks::Broker::for_tests();
    let input = json!({
        "id":"x",
        "rows":[{"sku":"a","qty":2},{"sku":"b","qty":0}],
        "tags":["x","y"],
        "bag":{"a":1,"b":2}
    });
    let bind = |e: &str| bind_expr(&flow, &broker, &input, e);

    // $jmespath: 投影 / 过滤 / 管道 / 函数
    assert_eq!(
        bind("={{ $jmespath($json.rows, '[?qty > `1`].sku | [0]') }}").unwrap(),
        [[json!("a")]]
    );
    assert_eq!(
        bind("={{ $jmespath($json.bag, 'keys(@) | length(@)') }}").unwrap(),
        [[json!(2)]]
    );
    assert_eq!(
        bind("={{ $jmespath($json, 'rows[*].sku') }}").unwrap(),
        [[json!(["a", "b"])]]
    );
    let bad = bind("={{ $jmespath($json, 'rows[') }}").unwrap_err();
    assert!(
        bad.contains("jmespath") || bad.contains("JMESPath"),
        "{bad}"
    );

    // $if
    assert_eq!(
        bind("={{ $if($json.id === 'x', 'hit', 'miss') }}").unwrap(),
        [[json!("hit")]]
    );
    assert_eq!(
        bind("={{ $if($json.rows.length > 9, 1, 0) }}").unwrap(),
        [[json!(0)]]
    );

    // 展开：数组/对象（字段模式，避免 SQL 列表展开抢先解析 `[...]`）
    assert_eq!(
        bind_field_expr(&flow, &broker, &input, "={{ [...$json.tags, 'z'] }}").unwrap(),
        [[json!(["x", "y", "z"])]]
    );
    assert_eq!(
        bind("={{ {...$json.bag, \"b\": 9} }}").unwrap(),
        [[json!({"a":1,"b":9})]]
    );
    assert_eq!(
        bind("={{ {id: $json.id, ...$json.bag} }}").unwrap(),
        [[json!({"id":"x","a":1,"b":2})]]
    );
    let wrong = bind_field_expr(&flow, &broker, &input, "={{ [...$json.bag] }}").unwrap_err();
    assert!(wrong.contains("spread"), "{wrong}");

    // `$if` 只求值被选中的分支：未选中的 `$json.absent.x` 不该让整条表达式失败
    assert_eq!(
        bind("={{ $if(true, 'ok', $json.absent.x) }}").unwrap(),
        [[json!("ok")]]
    );
    assert_eq!(
        bind("={{ $if($json.rows.length > 9, $json.absent.x, 'no') }}").unwrap(),
        [[json!("no")]]
    );
}

#[tokio::test]
async fn plain_equals_prefix_evaluates_like_the_braced_form() {
    let input = json!({"name": "alice", "price": 3, "qty": 5, "rows": [{"sku": "a"}]});
    let flow = json!({"nodes": [], "connections": {}});
    let broker = crate::tasks::Broker::for_tests();

    // n8n 的纯前缀写法与花括号写法必须得到同一个结果
    for (plain, braced) in [
        ("=$json.name", "={{ $json.name }}"),
        ("=$json.price * $json.qty", "={{ $json.price * $json.qty }}"),
        ("=$json.rows[0].sku", "={{ $json.rows[0].sku }}"),
        (
            "=$if($json.price > 1, $json.name, 'none')",
            "={{ $if($json.price > 1, $json.name, 'none') }}",
        ),
    ] {
        let plain_out = bind_field_expr(&flow, &broker, &input, plain).unwrap();
        let braced_out = bind_field_expr(&flow, &broker, &input, braced).unwrap();
        assert_eq!(plain_out, braced_out, "{plain} 应与 {braced} 等价");
    }

    // 类型要保留：算术结果是数字而不是字符串
    let out = bind_field_expr(&flow, &broker, &input, "=$json.price * $json.qty").unwrap();
    assert_eq!(out[0][0], json!(15));

    // `=` 后面不是表达式：保存期就报错，而不是把 `=` 吞掉当文本输出
    let bad = bind_field_expr(&flow, &broker, &input, "=hello").unwrap_err();
    assert!(bad.contains("表达式"), "{bad}");
}

#[tokio::test]
async fn array_methods_and_zoned_dates() {
    let flow = graph();
    let broker = crate::tasks::Broker::for_tests();
    let input = json!({"nums":[3,1,2],"words":["b","a"],"nested":[[1],[2,[3]]]});
    let bind = |e: &str| bind_expr(&flow, &broker, &input, e).unwrap()[0][0].clone();

    assert_eq!(bind("={{ $json.nums.slice(1) }}"), json!([1, 2]));
    assert_eq!(bind("={{ $json.nums.slice(-2) }}"), json!([1, 2]));
    assert_eq!(bind("={{ $json.nums.slice(0, 2) }}"), json!([3, 1]));
    assert_eq!(bind("={{ $json.nums.concat([9]).length }}"), json!(4));
    assert_eq!(bind("={{ $json.nums.reverse() }}"), json!([2, 1, 3]));
    assert_eq!(bind("={{ $json.nums.sort() }}"), json!([1, 2, 3]));
    assert_eq!(bind("={{ $json.words.sort() }}"), json!(["a", "b"]));
    assert_eq!(bind("={{ $json.nested.flat() }}"), json!([1, 2, [3]]));
    assert_eq!(bind("={{ $json.nested.flat(2) }}"), json!([1, 2, 3]));

    // 时区：zone 属性、setZone、toFormat 第二参
    assert_eq!(bind("={{ $now.zone }}"), json!("UTC"));
    let shanghai = bind("={{ $now.setZone('Asia/Shanghai') }}");
    assert!(shanghai.as_str().unwrap().ends_with("+08:00"), "{shanghai}");
    let local = bind("={{ $now.setZone('Asia/Shanghai').toFormat('yyyy-MM-dd HH:mm') }}");
    assert_eq!(local.as_str().unwrap().len(), 16, "{local}");
    let utc_hour = bind("={{ $now.hour }}").as_i64().unwrap();
    let sh_hour = bind("={{ $now.setZone('Asia/Shanghai').hour }}")
        .as_i64()
        .unwrap();
    assert_eq!((utc_hour + 8) % 24, sh_hour);
    let via_arg = bind("={{ $now.toFormat('HH', 'Asia/Shanghai') }}");
    assert_eq!(via_arg.as_str().unwrap().len(), 2);
    let bad = bind_expr(&flow, &broker, &input, "={{ $now.setZone('Mars/Base') }}").unwrap_err();
    assert!(bad.contains("time zone"), "{bad}");
}

fn http_flow(parameters: Value) -> Value {
    json!({
        "name":"hook",
        "nodes":[{"name":"Start","type":"n8n-nodes-base.manualTrigger"},
                 {"name":"Hook","type":"n8n-nodes-base.httpRequest","parameters":parameters}],
        "connections":{"Start":{"main":[[{"node":"Hook","type":"main","index":0}]]}}
    })
}

#[test]
fn http_node_accepts_the_n8n_parameter_surface() {
    let mut flow = http_flow(json!({
        "method":"POST",
        "url":"https://api.example.com/jobs",
        "authentication":"genericCredentialType",
        "genericAuthType":"httpBasicAuth",
        "sendQuery":true,
        "queryParameters":{"parameters":[{"name":"since","value":"={{ $json.since }}"}]},
        "sendHeaders":true,
        "headerParameters":{"parameters":[{"name":"X-Trace","value":"={{ $json.id }}"}]},
        "sendBody":true,
        "contentType":"json",
        "jsonBody":"={{ $json }}",
        "options":{"timeout":5000,"response":{"response":{"neverError":true,"responseFormat":"text"}}}
    }));
    flow["nodes"][1]["credentials"] = json!({"httpBasicAuth":{"id":"api"}});
    validate(&flow).unwrap();
    assert_eq!(credential_type(&flow["nodes"][1]), Some("httpBasicAuth"));

    // header / query auth resolve to their own kinds
    for (kind, id) in [("httpHeaderAuth", "h"), ("httpQueryAuth", "q")] {
        let mut flow = http_flow(json!({
            "method":"GET","url":"https://api.example.com/x",
            "authentication":"genericCredentialType","genericAuthType":kind,"sendBody":false
        }));
        flow["nodes"][1]["credentials"] = json!({kind:{"id":id}});
        validate(&flow).unwrap();
        assert_eq!(credential_type(&flow["nodes"][1]), Some(kind));
    }

    // form and raw bodies
    validate(&http_flow(json!({
        "method":"POST","url":"https://api.example.com/f","sendBody":true,
        "contentType":"form-urlencoded","specifyBody":"keypair",
        "bodyParameters":{"parameters":[{"name":"a","value":"1"}]}
    })))
    .unwrap();
    validate(&http_flow(json!({
        "method":"POST","url":"https://api.example.com/r","sendBody":true,
        "contentType":"raw","rawContentType":"text/plain","body":"={{ $json.text }}"
    })))
    .unwrap();
    // placeholder rows with no name are ignored, not rejected
    validate(&http_flow(json!({
        "method":"GET","url":"https://api.example.com/p","sendHeaders":true,
        "headerParameters":{"parameters":[{"name":"","value":""}]}
    })))
    .unwrap();

    // pagination: responseContainsNextURL, both completion modes
    validate(&http_flow(json!({
        "method":"GET","url":"https://api.example.com/pages",
        "options":{"pagination":{
            "paginationMode":"responseContainsNextURL",
            "nextURL":"={{ $response.body.next }}"
        }}
    })))
    .unwrap();
    validate(&http_flow(json!({
        "method":"GET","url":"https://api.example.com/pages",
        "options":{"pagination":{
            "paginationMode":"responseContainsNextURL",
            "nextURL":"={{ $response.body.next }}",
            "paginationCompleteWhen":"other",
            "completeExpression":"={{ $response.statusCode !== 200 }}"
        }}
    })))
    .unwrap();
}

#[test]
fn pagination_rejects_what_it_cannot_honour() {
    for pagination in [
        json!({"paginationMode":"updateAParameterInEachRequest","request":{"parameters":[]}}),
        json!({"paginationMode":"responseContainsNextURL"}),
        json!({"paginationMode":"responseContainsNextURL","nextURL":"https://api.example.com/2"}),
        json!({"paginationMode":"responseContainsNextURL","nextURL":"={{ $response.body.next }}","paginationCompleteWhen":"other"}),
        json!({"paginationMode":"responseContainsNextURL","nextURL":"={{ $response.body.next }}","maxPages":3}),
    ] {
        let flow = http_flow(json!({
            "method":"GET","url":"https://api.example.com/pages","options":{"pagination":pagination}
        }));
        assert!(validate(&flow).is_err(), "{pagination}");
    }

    // `$response` parses anywhere but only resolves inside the pagination loop,
    // so a stray reference fails loudly instead of silently reading null.
    let flow = json!({
        "name":"hook",
        "nodes":[{"name":"Start","type":"n8n-nodes-base.manualTrigger"},
                 {"name":"Set","type":"n8n-nodes-base.set","parameters":{"assignments":{"assignments":[
                     {"id":"a","name":"x","value":"={{ $response.body }}"}]}}}],
        "connections":{"Start":{"main":[[{"node":"Set","type":"main","index":0}]]}}
    });
    let broker = crate::tasks::Broker::for_tests();
    let bad = bind_field_expr(&flow, &broker, &json!({}), "={{ $response.body }}").unwrap_err();
    assert!(bad.contains("$response"), "{bad}");
}

#[test]
fn http_node_rejects_unsupported_shapes() {
    let cases = [
        json!({"method":"GET","url":"https://api.example.com/x","options":{"redirect":1}}),
        json!({"method":"GET","url":"https://api.example.com/x","authentication":"genericCredentialType","genericAuthType":"httpDigestAuth"}),
        json!({"method":"POST","url":"https://api.example.com/x","sendBody":true,"contentType":"binary"}),
        json!({"method":"POST","url":"https://api.example.com/x","sendBody":true,"contentType":"raw"}),
        json!({"method":"POST","url":"https://api.example.com/x","sendBody":true,"contentType":"json"}),
        json!({"method":"POST","url":"https://api.example.com/x","sendBody":true,"contentType":"form-urlencoded","bodyParameters":{"parameters":[]}}),
        json!({"method":"GET","url":"https://api.example.com/x","sendHeaders":true,"headerParameters":[]}),
    ];
    for case in cases {
        let flow = http_flow(case.clone());
        assert!(validate(&flow).is_err(), "{case}");
    }
    // credentials attached while authentication is none must not be ignored
    let mut flow = http_flow(json!({"method":"GET","url":"https://api.example.com/x"}));
    flow["nodes"][1]["credentials"] = json!({"httpBasicAuth":{"id":"a"}});
    assert!(validate(&flow).is_err());
}

#[tokio::test]
async fn http_urls_accept_templates_but_reject_authority_changes() {
    let mut flow = json!({
        "name":"http",
        "nodes":[{"name":"Start","type":"n8n-nodes-base.manualTrigger"},
                 {"name":"Hook","type":"n8n-nodes-base.httpRequest","parameters":{
                     "method":"GET","url":"=https://api.example.com/jobs/{{ $json.id }}","sendBody":false}}],
        "connections":{"Start":{"main":[[{"node":"Hook","type":"main","index":0}]]}}
    });
    validate(&flow).unwrap();
    for bad in [
        "https://api.example.com/a b",
        "https://user:pw@api.example.com/x",
        "ftp://api.example.com/x",
        "file:///etc/passwd",
    ] {
        flow["nodes"][1]["parameters"]["url"] = json!(bad);
        assert!(validate(&flow).is_err(), "{bad}");
    }
}

// --- P0 transform and flow nodes ---

fn p0_flow(nodes: Value, connections: Value) -> Value {
    json!({"name":"p0","nodes":nodes,"connections":connections})
}

fn number_rule(left: &str, op: &str, right: f64) -> Value {
    json!({
        "options":{"caseSensitive":true,"typeValidation":"strict","version":2},
        "conditions":[{"id":"c","leftValue":left,"operator":{"type":"number","operation":op},"rightValue":right}],
        "combinator":"and"
    })
}

async fn node_rows(flow: &Value, node: &str, items: &[Value]) -> Vec<Value> {
    let result = run(flow, "Start", items, &HashMap::new(), "1").await;
    assert!(result.get("error").is_none(), "{}", result["error"]);
    assert!(
        result["runData"].get(node).is_some(),
        "node {node} never ran"
    );
    result["runData"][node][0]["data"]["main"][0]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn filter_keeps_matching_items_with_paired_provenance() {
    let flow = p0_flow(
        json!([
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            {"name":"F","type":"n8n-nodes-base.filter","parameters":{"conditions":number_rule("={{ $json.v }}","gt",1.)}},
            {"name":"End","type":"n8n-nodes-base.noOp"}
        ]),
        json!({
            "Start":{"main":[[{"node":"F","type":"main","index":0}]]},
            "F":{"main":[[{"node":"End","type":"main","index":0}]]}
        }),
    );
    let rows = node_rows(
        &flow,
        "F",
        &[json!({"v":1}), json!({"v":2}), json!({"v":3})],
    )
    .await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["json"], json!({"v":2}));
    assert_eq!(rows[0]["pairedItem"]["item"], 1);
    assert_eq!(rows[1]["json"], json!({"v":3}));
}

#[tokio::test]
async fn sort_orders_by_fields_descending_and_keeps_ties_stable() {
    let sort = |fields: Value| {
        p0_flow(
            json!([
                {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
                {"name":"S","type":"n8n-nodes-base.sort","parameters":{"type":"simple","sortFieldsUi":{"sortField":fields}}},
                {"name":"End","type":"n8n-nodes-base.noOp"}
            ]),
            json!({
                "Start":{"main":[[{"node":"S","type":"main","index":0}]]},
                "S":{"main":[[{"node":"End","type":"main","index":0}]]}
            }),
        )
    };
    let input = [json!({"v":3}), json!({"v":1}), json!({"v":2})];
    let rows = node_rows(
        &sort(json!([{"fieldName":"v","order":"ascending"}])),
        "S",
        &input,
    )
    .await;
    let values: Vec<i64> = rows
        .iter()
        .map(|r| r["json"]["v"].as_i64().unwrap())
        .collect();
    assert_eq!(values, [1, 2, 3]);
    let indices: Vec<i64> = rows
        .iter()
        .map(|r| r["pairedItem"]["item"].as_i64().unwrap())
        .collect();
    assert_eq!(indices, [1, 2, 0]);

    let rows = node_rows(
        &sort(json!([{"fieldName":"v","order":"descending"}])),
        "S",
        &input,
    )
    .await;
    let values: Vec<i64> = rows
        .iter()
        .map(|r| r["json"]["v"].as_i64().unwrap())
        .collect();
    assert_eq!(values, [3, 2, 1]);

    // Multi-key with a stable tie-break on the original order.
    let tie = [
        json!({"a":1,"b":2}),
        json!({"a":1,"b":1}),
        json!({"a":0,"b":9}),
    ];
    let rows = node_rows(
        &sort(json!([{"fieldName":"a","order":"ascending"},{"fieldName":"b","order":"ascending"}])),
        "S",
        &tie,
    )
    .await;
    let keys: Vec<(i64, i64)> = rows
        .iter()
        .map(|r| {
            (
                r["json"]["a"].as_i64().unwrap(),
                r["json"]["b"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(keys, [(0, 9), (1, 1), (1, 2)]);
}

#[tokio::test]
async fn aggregate_collapses_every_item_into_one() {
    let flow = p0_flow(
        json!([
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            {"name":"A","type":"n8n-nodes-base.aggregate","parameters":{"aggregate":"aggregateAllItemData","destinationFieldName":"data"}},
            {"name":"End","type":"n8n-nodes-base.noOp"}
        ]),
        json!({
            "Start":{"main":[[{"node":"A","type":"main","index":0}]]},
            "A":{"main":[[{"node":"End","type":"main","index":0}]]}
        }),
    );
    let rows = node_rows(&flow, "A", &[json!({"v":1}), json!({"v":2})]).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["json"], json!({"data":[{"v":1},{"v":2}]}));
}

#[tokio::test]
async fn limit_keeps_head_or_tail() {
    let limit = |max: i64, keep: &str| {
        p0_flow(
            json!([
                {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
                {"name":"L","type":"n8n-nodes-base.limit","parameters":{"maxItems":max,"keep":keep}},
                {"name":"End","type":"n8n-nodes-base.noOp"}
            ]),
            json!({
                "Start":{"main":[[{"node":"L","type":"main","index":0}]]},
                "L":{"main":[[{"node":"End","type":"main","index":0}]]}
            }),
        )
    };
    let input = [json!({"v":1}), json!({"v":2}), json!({"v":3})];
    let rows = node_rows(&limit(2, "firstItems"), "L", &input).await;
    assert_eq!(rows[0]["pairedItem"]["item"], 0);
    assert_eq!(rows.last().unwrap()["pairedItem"]["item"], 1);
    let rows = node_rows(&limit(2, "lastItems"), "L", &input).await;
    assert_eq!(rows[0]["pairedItem"]["item"], 1);
    assert_eq!(rows.last().unwrap()["pairedItem"]["item"], 2);
}

#[tokio::test]
async fn remove_duplicates_keeps_first_and_drops_consecutive() {
    let dedupe = |operation: &str| {
        p0_flow(
            json!([
                {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
                {"name":"D","type":"n8n-nodes-base.removeDuplicates","parameters":{"operation":operation,"compare":"allFields"}},
                {"name":"End","type":"n8n-nodes-base.noOp"}
            ]),
            json!({
                "Start":{"main":[[{"node":"D","type":"main","index":0}]]},
                "D":{"main":[[{"node":"End","type":"main","index":0}]]}
            }),
        )
    };
    let input = [
        json!({"v":1}),
        json!({"v":1}),
        json!({"v":2}),
        json!({"v":1}),
    ];
    let rows = node_rows(&dedupe("removeDuplicates"), "D", &input).await;
    let indices: Vec<i64> = rows
        .iter()
        .map(|r| r["pairedItem"]["item"].as_i64().unwrap())
        .collect();
    assert_eq!(indices, [0, 2]);
    let rows = node_rows(&dedupe("removeConsecutiveDuplicates"), "D", &input).await;
    let indices: Vec<i64> = rows
        .iter()
        .map(|r| r["pairedItem"]["item"].as_i64().unwrap())
        .collect();
    assert_eq!(indices, [0, 2, 3]);
}

#[tokio::test]
async fn split_out_follows_n8n_destination_and_missing_field_rules() {
    let split = |parameters: Value| {
        p0_flow(
            json!([
                {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
                {"name":"S","type":"n8n-nodes-base.splitOut","parameters":parameters},
                {"name":"End","type":"n8n-nodes-base.noOp"}
            ]),
            json!({
                "Start":{"main":[[{"node":"S","type":"main","index":0}]]},
                "S":{"main":[[{"node":"End","type":"main","index":0}]]}
            }),
        )
    };
    let rows = node_rows(
        &split(json!({"fieldToSplitOut":"items","include":"noOtherFields","destinationFieldName":"value"})),
        "S",
        &[json!({"items":[1,2,3]})],
    ).await;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["json"], json!({"value":1}));
    assert_eq!(rows[2]["pairedItem"]["item"], 0);

    // 对象字段取 Object.values；destinationFieldName 在 options 里（新版 n8n 的位置）
    let rows = node_rows(
        &split(json!({"fieldToSplitOut":"map","include":"allOtherFields","options":{"destinationFieldName":"value"}})),
        "S",
        &[json!({"map":{"a":1,"b":2},"tag":"t"})],
    ).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["json"], json!({"value":1,"tag":"t"}));
    assert_eq!(rows[1]["json"], json!({"value":2,"tag":"t"}));

    // destinationFieldName 为空且元素是对象：元素字段并进 item
    let rows = node_rows(
        &split(json!({"fieldToSplitOut":"rows","include":"noOtherFields","options":{"destinationFieldName":""}})),
        "S",
        &[json!({"rows":[{"a":1},{"b":2}]})],
    ).await;
    assert_eq!(rows[0]["json"], json!({"a":1}));
    assert_eq!(rows[1]["json"], json!({"b":2}));

    // 没有 destinationFieldName 时字段名等于 fieldToSplitOut
    let rows = node_rows(
        &split(json!({"fieldToSplitOut":"items","include":"noOtherFields"})),
        "S",
        &[json!({"items":[7]})],
    )
    .await;
    assert_eq!(rows[0]["json"], json!({"items":7}));

    // selectedOtherFields 只携带指定字段
    let rows = node_rows(
        &split(json!({"fieldToSplitOut":"items","include":"selectedOtherFields","fieldsToInclude":"tag,skip","options":{"destinationFieldName":"v"}})),
        "S",
        &[json!({"items":[1],"tag":"t","other":9})],
    ).await;
    assert_eq!(rows[0]["json"], json!({"v":1,"tag":"t"}));

    // 字段缺失：n8n 产出 0 条，不报错
    let rows = node_rows(
        &split(json!({"fieldToSplitOut":"nope","include":"noOtherFields"})),
        "S",
        &[json!({"items":[1]})],
    )
    .await;
    assert!(rows.is_empty(), "{rows:?}");
}

#[tokio::test]
async fn switch_routes_items_across_dynamic_ports() {
    let flow = p0_flow(
        json!([
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            {"name":"R","type":"n8n-nodes-base.switch","parameters":{
                "mode":"rules",
                "rules":{"values":[
                    {"conditions":number_rule("={{ $json.v }}","gte",10.),"renameOutput":false,"outputKey":"big"}
                ]},
                "options":{"fallbackOutput":"extra"}
            }},
            {"name":"High","type":"n8n-nodes-base.noOp","position":[400,0]},
            {"name":"Other","type":"n8n-nodes-base.noOp","position":[400,200]}
        ]),
        json!({
            "Start":{"main":[[{"node":"R","type":"main","index":0}]]},
            "R":{"main":[
                [{"node":"High","type":"main","index":0}],
                [{"node":"Other","type":"main","index":0}]
            ]}
        }),
    );
    let result = run(
        &flow,
        "Start",
        &[json!({"v":20}), json!({"v":5})],
        &HashMap::new(),
        "1",
    )
    .await;
    assert!(result.get("error").is_none(), "{}", result["error"]);
    let routed = &result["runData"]["R"][0]["data"]["main"];
    assert_eq!(routed[0].as_array().unwrap().len(), 1);
    assert_eq!(routed[0][0]["json"], json!({"v":20}));
    assert_eq!(routed[0][0]["pairedItem"]["item"], 0);
    assert_eq!(routed[1][0]["json"], json!({"v":5}));
    assert_eq!(routed[1][0]["pairedItem"]["item"], 1);
}

/// IF 分流后再追加合流：下游引用 `$('Start').item` 必须逐行追溯，
/// 每行记的是它自己那条输入，而不是共享祖先的第 0 行。
fn split_append_flow(after: Value) -> Value {
    p0_flow(
        json!([
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            {"name":"Route","type":"n8n-nodes-base.if","position":[260,100],
             "parameters":{"conditions":number_rule("={{ $json.v }}","equals",1.)}},
            {"name":"Left","type":"n8n-nodes-base.noOp","position":[520,100]},
            {"name":"Right","type":"n8n-nodes-base.noOp","position":[780,100]},
            {"name":"Merge","type":"n8n-nodes-base.merge","position":[1040,100],"parameters":{"mode":"append"}},
            {"name":"After","type":"n8n-nodes-base.set","position":[1300,100],"parameters":after}
        ]),
        json!({
            "Start":{"main":[[{"node":"Route","type":"main","index":0}]]},
            "Route":{"main":[[{"node":"Left","type":"main","index":0}],[{"node":"Right","type":"main","index":0}]]},
            "Left":{"main":[[{"node":"Merge","type":"main","index":0}]]},
            "Right":{"main":[[{"node":"Merge","type":"main","index":1}]]},
            "Merge":{"main":[[{"node":"After","type":"main","index":0}]]}
        }),
    )
}

fn start_id_set() -> Value {
    json!({
        "assignments":{"assignments":[{"id":"q","name":"seen","type":"string","value":"={{ $('Start').item.json.id }}"}]},
        "includeOtherFields":true
    })
}

#[tokio::test]
async fn merge_append_pairs_every_row_with_its_own_input_row() {
    let flow = split_append_flow(start_id_set());
    let result = run(
        &flow,
        "Start",
        &[json!({"v":1,"id":"A"}), json!({"v":2,"id":"B"})],
        &HashMap::new(),
        "1",
    )
    .await;
    assert!(result.get("error").is_none(), "{}", result["error"]);

    // 两行分别来自 input 0 / input 1 的第 0 行
    let merged = result["runData"]["Merge"][0]["data"]["main"][0]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(merged.len(), 2);
    assert_eq!(merged[0]["pairedItem"], json!({"item":0,"input":0}));
    assert_eq!(merged[1]["pairedItem"], json!({"item":0,"input":1}));

    let after = result["runData"]["After"][0]["data"]["main"][0]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(after[0]["json"]["seen"], "A");
    assert_eq!(after[1]["json"]["seen"], "B");
}

#[tokio::test]
async fn empty_branch_still_reaches_the_join_through_intermediate_nodes() {
    let flow = split_append_flow(start_id_set());
    let result = run(
        &flow,
        "Start",
        &[json!({"v":1,"id":"A"})],
        &HashMap::new(),
        "1",
    )
    .await;
    assert!(result.get("error").is_none(), "{}", result["error"]);

    // Right 没有数据，但它的空结果必须传到 Merge，否则 Merge/After 会被静默跳过。
    for node in ["Left", "Merge", "After"] {
        assert!(result["runData"].get(node).is_some(), "{node} 没有执行");
    }
    assert!(
        result["runData"].get("Right").is_none(),
        "空分支不该产生 run"
    );
    let merged = result["runData"]["Merge"][0]["data"]["main"][0]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0]["json"]["id"], "A");
}

#[tokio::test]
async fn merge_position_rows_trace_both_inputs() {
    let flow = p0_flow(
        json!([
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            {"name":"Left","type":"n8n-nodes-base.noOp","position":[200,0]},
            {"name":"Right","type":"n8n-nodes-base.noOp","position":[200,200]},
            {"name":"Merge","type":"n8n-nodes-base.merge","parameters":{
                "mode":"combine","combinationMode":"mergeByPosition"}},
            {"name":"After","type":"n8n-nodes-base.set","parameters":{
                "assignments":{"assignments":[{"id":"q","name":"seen","type":"string",
                    "value":"={{ $('Left').item.json.id + '-' + $('Right').item.json.id }}"}]},
                "includeOtherFields":true}}
        ]),
        json!({
            "Start":{"main":[[{"node":"Left","type":"main","index":0},{"node":"Right","type":"main","index":0}]]},
            "Left":{"main":[[{"node":"Merge","type":"main","index":0}]]},
            "Right":{"main":[[{"node":"Merge","type":"main","index":1}]]},
            "Merge":{"main":[[{"node":"After","type":"main","index":0}]]}
        }),
    );
    let items = [json!({"id":"A","a":1}), json!({"id":"B","a":2})];
    let result = run(&flow, "Start", &items, &HashMap::new(), "1").await;
    assert!(result.get("error").is_none(), "{}", result["error"]);
    let rows = result["runData"]["After"][0]["data"]["main"][0]
        .as_array()
        .unwrap()
        .clone();
    // 合并行同时来自两侧：两条来源都在，两侧都能各自回查
    assert_eq!(rows[0]["json"]["seen"], "A-A");
    assert_eq!(rows[1]["json"]["seen"], "B-B");
    let merged = result["runData"]["Merge"][0]["data"]["main"][0]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        merged[0]["pairedItem"],
        json!([{"item":0,"input":0},{"item":0,"input":1}])
    );
    assert_eq!(
        merged[1]["pairedItem"],
        json!([{"item":1,"input":0},{"item":1,"input":1}])
    );
}

#[tokio::test]
async fn merge_append_joins_branches_even_when_one_is_empty() {
    let flow = p0_flow(
        json!([
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            {"name":"Left","type":"n8n-nodes-base.noOp","position":[200,0]},
            {"name":"Right","type":"n8n-nodes-base.filter","position":[200,200],"parameters":{"conditions":number_rule("={{ $json.v }}","gt",100.)}},
            {"name":"Merge","type":"n8n-nodes-base.merge","parameters":{"mode":"append"}},
            {"name":"End","type":"n8n-nodes-base.noOp"}
        ]),
        json!({
            "Start":{"main":[[{"node":"Left","type":"main","index":0},{"node":"Right","type":"main","index":0}]]},
            "Left":{"main":[[{"node":"Merge","type":"main","index":0}]]},
            "Right":{"main":[[{"node":"Merge","type":"main","index":1}]]},
            "Merge":{"main":[[{"node":"End","type":"main","index":0}]]}
        }),
    );
    // Right filters everything out, but merge still waits for its (empty) arrival.
    let rows = node_rows(&flow, "Merge", &[json!({"v":1})]).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["json"], json!({"v":1}));
}

#[tokio::test]
async fn merge_combine_by_fields_joins_the_second_branch() {
    let flow = p0_flow(
        json!([
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            {"name":"Left","type":"n8n-nodes-base.noOp","position":[200,0]},
            {"name":"Right","type":"n8n-nodes-base.filter","position":[200,200],"parameters":{"conditions":number_rule("={{ $json.v }}","gt",1.)}},
            {"name":"Merge","type":"n8n-nodes-base.merge","parameters":{"mode":"combineByFields","fieldsToMatchString":"v"}},
            {"name":"End","type":"n8n-nodes-base.noOp"}
        ]),
        json!({
            "Start":{"main":[[{"node":"Left","type":"main","index":0},{"node":"Right","type":"main","index":0}]]},
            "Left":{"main":[[{"node":"Merge","type":"main","index":0}]]},
            "Right":{"main":[[{"node":"Merge","type":"main","index":1}]]},
            "Merge":{"main":[[{"node":"End","type":"main","index":0}]]}
        }),
    );
    let rows = node_rows(
        &flow,
        "Merge",
        &[json!({"v":1,"a":"x"}), json!({"v":2,"a":"y"})],
    )
    .await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["json"], json!({"v":2,"a":"y"}));
}

#[tokio::test]
async fn wait_passes_through_and_long_blocks_are_rejected() {
    let wait = |parameters: Value| {
        p0_flow(
            json!([
                {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
                {"name":"W","type":"n8n-nodes-base.wait","parameters":parameters},
                {"name":"End","type":"n8n-nodes-base.noOp"}
            ]),
            json!({
                "Start":{"main":[[{"node":"W","type":"main","index":0}]]},
                "W":{"main":[[{"node":"End","type":"main","index":0}]]}
            }),
        )
    };
    let rows = node_rows(
        &wait(json!({"resume":"timeInterval","amount":0,"unit":"seconds"})),
        "W",
        &[json!({"v":1})],
    )
    .await;
    assert_eq!(rows[0]["json"], json!({"v":1}));
    assert_eq!(rows[0]["pairedItem"]["item"], 0);
    let flow = wait(json!({"resume":"timeInterval","amount":1,"unit":"hours"}));
    let error = validate(&flow).unwrap_err();
    assert!(error.contains("30s"), "{error}");
    let flow = wait(json!({"resume":"webhook"}));
    assert!(validate(&flow).is_err());
}

#[tokio::test]
async fn stop_and_error_fails_the_execution_with_the_message() {
    let flow = p0_flow(
        json!([
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            {"name":"S","type":"n8n-nodes-base.stopAndError","parameters":{"errorMessage":"boom"}}
        ]),
        json!({
            "Start":{"main":[[{"node":"S","type":"main","index":0}]]}
        }),
    );
    let result = run(&flow, "Start", &[json!({})], &HashMap::new(), "1").await;
    assert_eq!(result["error"]["message"], "boom");
    assert_eq!(result["runData"]["S"][0]["executionStatus"], "error");
}

#[test]
fn p0_nodes_reject_unsupported_modes_at_admission() {
    let flow = |kind: &str, parameters: Value| {
        p0_flow(
            json!([
                {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
                {"name":"N","type":kind,"parameters":parameters},
                {"name":"End","type":"n8n-nodes-base.noOp"}
            ]),
            json!({
                "Start":{"main":[[{"node":"N","type":"main","index":0}]]},
                "N":{"main":[[{"node":"End","type":"main","index":0}]]}
            }),
        )
    };
    assert!(
        validate(&flow(
            "n8n-nodes-base.sort",
            json!({"type":"random","sortFieldsUi":{"sortField":[{"fieldName":"v"}]}})
        ))
        .is_err()
    );
    assert!(
        validate(&flow(
            "n8n-nodes-base.merge",
            json!({"mode":"combineBySql"})
        ))
        .is_err()
    );
    assert!(validate(&flow("n8n-nodes-base.switch", json!({"mode":"expression"}))).is_err());
    // append 现在按 n8n v1 放宽到 2..=10，11 个输入仍拒绝
    assert!(
        validate(&flow(
            "n8n-nodes-base.merge",
            json!({"mode":"append","numberInputs":11})
        ))
        .is_err()
    );
    // combine 只有三种 combinationMode，5 个 input1 之外的值拒绝
    assert!(
        validate(&flow(
            "n8n-nodes-base.merge",
            json!({"mode":"combine","combinationMode":"mergeBySql"})
        ))
        .is_err()
    );
    assert!(
        validate(&flow(
            "n8n-nodes-base.merge",
            json!({"mode":"combine","options":{"clashHandling":{"values":{"resolveClash":"addSuffix"}}}})
        ))
        .is_err()
    );
    // errorObject 是 n8n 支持但我们显式拒绝的类型，不能静默回落成 errorMessage
    assert!(
        validate(&flow(
            "n8n-nodes-base.stopAndError",
            json!({"errorType":"errorObject","errorObject":"={{ { \"x\": 1 } }}"})
        ))
        .is_err()
    );
    assert!(validate(&flow("n8n-nodes-base.wait", json!({"resume":"form"}))).is_err());
}

/// 两条输入分支的 merge 夹具：Start 单条 {left:[...], right:[...]}，两侧各用一个
/// `splitOut`（destinationFieldName 为空 → 对象元素字段并进 item）铺成两路数据。
fn merge_fixture(parameters: Value) -> Value {
    p0_flow(
        json!([
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            {"name":"Left","type":"n8n-nodes-base.splitOut","position":[200,0],"parameters":{
                "fieldToSplitOut":"left","include":"noOtherFields","options":{"destinationFieldName":""}
            }},
            {"name":"Right","type":"n8n-nodes-base.splitOut","position":[200,200],"parameters":{
                "fieldToSplitOut":"right","include":"noOtherFields","options":{"destinationFieldName":""}
            }},
            {"name":"Merge","type":"n8n-nodes-base.merge","parameters":parameters},
            {"name":"End","type":"n8n-nodes-base.noOp"}
        ]),
        json!({
            "Start":{"main":[[{"node":"Left","type":"main","index":0},{"node":"Right","type":"main","index":0}]]},
            "Left":{"main":[[{"node":"Merge","type":"main","index":0}]]},
            "Right":{"main":[[{"node":"Merge","type":"main","index":1}]]},
            "Merge":{"main":[[{"node":"End","type":"main","index":0}]]}
        }),
    )
}

/// 给两侧各喂一组数据：`one` 走 input 1，`two` 走 input 2。
async fn node_rows2(flow: &Value, node: &str, one: &[Value], two: &[Value]) -> Vec<Value> {
    node_rows(flow, node, &[json!({"left":one,"right":two})]).await
}

#[tokio::test]
async fn merge_by_fields_supports_join_modes_and_field_pairs() {
    // mergeByFields.values 允许两侧字段名不同：左 name / 右 who
    let flow = merge_fixture(json!({
        "mode":"combine",
        "combinationMode":"mergeByFields",
        "mergeByFields":{"values":[{"field1":"name","field2":"who"}]},
        "joinMode":"keepMatches",
        "options":{"multipleMatches":"all"}
    }));
    let one = [
        json!({"name":"a","n":1}),
        json!({"name":"b","n":2}),
        json!({"name":"c","n":3}),
    ];
    let two = [
        json!({"who":"b","w":20}),
        json!({"who":"b","w":21}),
        json!({"who":"z","w":9}),
    ];
    let rows = node_rows2(&flow, "Merge", &one, &two).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["json"], json!({"name":"b","n":2,"who":"b","w":20}));
    assert_eq!(rows[1]["json"], json!({"name":"b","n":2,"who":"b","w":21}));

    // multipleMatches: first 只留一条
    let flow = merge_fixture(json!({
        "mode":"combine","combinationMode":"mergeByFields",
        "mergeByFields":{"values":[{"field1":"name","field2":"who"}]},
        "options":{"multipleMatches":"first"}
    }));
    let rows = node_rows2(&flow, "Merge", &one, &two).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["json"]["w"], 20);

    // keepEverything：匹配的合并，不匹配的两侧都留
    let flow = merge_fixture(json!({
        "mode":"combine","combinationMode":"mergeByFields",
        "mergeByFields":{"values":[{"field1":"name","field2":"who"}]},
        "joinMode":"keepEverything"
    }));
    let rows = node_rows2(&flow, "Merge", &one, &two).await;
    assert_eq!(rows.len(), 5, "{rows:?}");

    // keepNonMatches + outputDataFrom=both：带 _source 标记
    let flow = merge_fixture(json!({
        "mode":"combine","combinationMode":"mergeByFields",
        "mergeByFields":{"values":[{"field1":"name","field2":"who"}]},
        "joinMode":"keepNonMatches","outputDataFrom":"both"
    }));
    let rows = node_rows2(&flow, "Merge", &one, &two).await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[0]["json"]["_source"], "input1");
    assert_eq!(rows[0]["json"]["name"], "a");
    assert_eq!(rows.last().unwrap()["json"]["_source"], "input2");

    // enrichInput2：匹配项 + 输入 2 的漏项；冲突时默认偏向输入 1
    let flow = merge_fixture(json!({
        "mode":"combine","combinationMode":"mergeByFields",
        "mergeByFields":{"values":[{"field1":"name","field2":"who"}]},
        "joinMode":"enrichInput2","options":{"multipleMatches":"first"}
    }));
    let rows = node_rows2(
        &flow,
        "Merge",
        &[json!({"name":"b","n":2})],
        &[json!({"who":"b","n":99,"w":20}), json!({"who":"z","w":9})],
    )
    .await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["json"], json!({"name":"b","n":2,"who":"b","w":20}));
    assert_eq!(rows[1]["json"], json!({"who":"z","w":9}));

    // outputDataFrom=input1：输出输入 1 的原样数据
    let flow = merge_fixture(json!({
        "mode":"combine","combinationMode":"mergeByFields",
        "mergeByFields":{"values":[{"field1":"name","field2":"who"}]},
        "outputDataFrom":"input1","options":{"multipleMatches":"first"}
    }));
    let rows = node_rows2(&flow, "Merge", &one, &two).await;
    assert_eq!(rows[0]["json"], json!({"name":"b","n":2}));

    // 一侧为空：keepMatches 无输出，keepEverything 吐出有数据的那侧
    let flow = merge_fixture(json!({
        "mode":"combine","combinationMode":"mergeByFields",
        "mergeByFields":{"values":[{"field1":"name","field2":"who"}]},
        "joinMode":"keepMatches"
    }));
    let rows = node_rows2(&flow, "Merge", &[json!({"name":"a"})], &[]).await;
    assert!(rows.is_empty(), "{rows:?}");
}

#[tokio::test]
async fn merge_by_position_multiplex_and_choose_branch() {
    let one = [json!({"a":1}), json!({"a":2}), json!({"a":3})];
    let two = [json!({"b":1}), json!({"b":2})];

    let flow = merge_fixture(json!({"mode":"combine","combinationMode":"mergeByPosition"}));
    let rows = node_rows2(&flow, "Merge", &one, &two).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["json"], json!({"a":1,"b":1}));

    let flow = merge_fixture(json!({
        "mode":"combine","combinationMode":"mergeByPosition","options":{"includeUnpaired":true}
    }));
    let rows = node_rows2(&flow, "Merge", &one, &two).await;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2]["json"], json!({"a":3}));

    let flow = merge_fixture(json!({"mode":"combine","combinationMode":"multiplex"}));
    let rows = node_rows2(&flow, "Merge", &one, &two).await;
    assert_eq!(rows.len(), 6);

    // chooseBranch 输出所选分支的全部 item（n8n 直接返回该端口的数据）
    let flow = merge_fixture(json!({"mode":"chooseBranch","output":"input2"}));
    let rows = node_rows2(&flow, "Merge", &one, &two).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["json"], json!({"b":1}));
    let flow = merge_fixture(json!({"mode":"chooseBranch"}));
    let rows = node_rows2(&flow, "Merge", &one, &two).await;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["json"], json!({"a":1}));
    // output=empty 输出一条空 item
    let flow = merge_fixture(json!({"mode":"chooseBranch","output":"empty"}));
    let rows = node_rows2(&flow, "Merge", &one, &two).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["json"], json!({}));
}

#[tokio::test]
async fn remove_duplicates_honours_compare_modes() {
    let dedupe = |parameters: Value| {
        p0_flow(
            json!([
                {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
                {"name":"D","type":"n8n-nodes-base.removeDuplicates","parameters":parameters},
                {"name":"End","type":"n8n-nodes-base.noOp"}
            ]),
            json!({
                "Start":{"main":[[{"node":"D","type":"main","index":0}]]},
                "D":{"main":[[{"node":"End","type":"main","index":0}]]}
            }),
        )
    };
    let input = [
        json!({"v":1,"tag":"a"}),
        json!({"v":1,"tag":"b"}),
        json!({"v":2,"tag":"a"}),
    ];
    // v2 默认 operation 就是 removeDuplicateInputItems
    let rows = node_rows(
        &dedupe(json!({"compare":"selectedFields","fieldsToCompare":"v"})),
        "D",
        &input,
    )
    .await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["pairedItem"]["item"], 0);
    assert_eq!(rows[1]["pairedItem"]["item"], 2);

    // allFieldsExcept：排除 tag 后按 v 去重
    let rows = node_rows(
        &dedupe(json!({"compare":"allFieldsExcept","fieldsToExclude":"tag"})),
        "D",
        &input,
    )
    .await;
    assert_eq!(rows.len(), 2);

    // removeOtherFields：只留被比较字段
    let rows = node_rows(
        &dedupe(json!({"compare":"selectedFields","fieldsToCompare":"v","options":{"removeOtherFields":true}})),
        "D",
        &input,
    )
    .await;
    assert_eq!(rows[0]["json"], json!({"v":1}));
}

#[tokio::test]
async fn aggregate_honours_include_modes_and_rename() {
    let aggregate = |parameters: Value| {
        p0_flow(
            json!([
                {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
                {"name":"A","type":"n8n-nodes-base.aggregate","parameters":parameters},
                {"name":"End","type":"n8n-nodes-base.noOp"}
            ]),
            json!({
                "Start":{"main":[[{"node":"A","type":"main","index":0}]]},
                "A":{"main":[[{"node":"End","type":"main","index":0}]]}
            }),
        )
    };
    let input = [json!({"v":1,"tag":"a","junk":true})];
    let rows = node_rows(
        &aggregate(json!({"aggregate":"aggregateAllItemData","include":"specifiedFields","fieldsToInclude":"v,tag"})),
        "A",
        &input,
    )
    .await;
    assert_eq!(rows[0]["json"], json!({"data":[{"v":1,"tag":"a"}]}));

    let rows = node_rows(
        &aggregate(json!({
            "aggregate":"aggregateAllItemData",
            "include":"allFieldsExcept","fieldsToExclude":"junk","destinationFieldName":"rows"
        })),
        "A",
        &input,
    )
    .await;
    assert_eq!(rows[0]["json"], json!({"rows":[{"v":1,"tag":"a"}]}));

    // aggregateIndividualFields + 逐字段 renameField
    let rows = node_rows(
        &aggregate(json!({
            "aggregate":"aggregateIndividualFields",
            "fieldsToAggregate":{"fieldToAggregate":[
                {"fieldToAggregate":"v","renameField":true,"outputFieldName":"values"},
                {"fieldToAggregate":"tag","renameField":false,"outputFieldName":"ignored"}
            ]}
        })),
        "A",
        &input,
    )
    .await;
    assert_eq!(rows[0]["json"], json!({"values":[1],"tag":["a"]}));

    // 不写 aggregate 时默认是 aggregateIndividualFields（与 n8n 一致）
    let rows = node_rows(
        &aggregate(json!({"fieldsToAggregate":{"fieldToAggregate":[{"fieldToAggregate":"v"}]}})),
        "A",
        &input,
    )
    .await;
    assert_eq!(rows[0]["json"], json!({"v":[1]}));
}

#[tokio::test]
async fn wait_accepts_expression_amounts() {
    let flow = p0_flow(
        json!([
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            {"name":"W","type":"n8n-nodes-base.wait","parameters":{
                "resume":"timeInterval","amount":"={{ $json.secs }}","unit":"seconds"
            }},
            {"name":"End","type":"n8n-nodes-base.noOp"}
        ]),
        json!({
            "Start":{"main":[[{"node":"W","type":"main","index":0}]]},
            "W":{"main":[[{"node":"End","type":"main","index":0}]]}
        }),
    );
    let started = std::time::Instant::now();
    let rows = node_rows(&flow, "W", &[json!({"secs":0.2})]).await;
    assert_eq!(rows.len(), 1);
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(200),
        "表达式 amount 没有被求值"
    );
}

/// 同一个输入端口收到两批数据（A 走 Left、B 走 Right，两路都接 Merge 输入 0），
/// 合流后每一行必须追溯到它自己那条源记录。0.8.1 只记「端口的最后一次来源」，
/// 于是 B 的批次把 A 的批次覆盖掉，A 被误认为 B——写库就是写错行。
#[tokio::test]
async fn merge_traces_rows_when_one_input_port_receives_several_batches() {
    let flow = p0_flow(
        json!([
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            {"name":"Route","type":"n8n-nodes-base.if","parameters":{"conditions":number_rule("={{ $json.v }}","equals",1.)}},
            {"name":"Left","type":"n8n-nodes-base.noOp"},
            {"name":"Right","type":"n8n-nodes-base.noOp"},
            {"name":"Merge","type":"n8n-nodes-base.merge","parameters":{"mode":"append","numberInputs":2}},
            {"name":"After","type":"n8n-nodes-base.set","parameters":{
                "assignments":{"assignments":[{"id":"q","name":"seen","type":"string",
                    "value":"={{ $('Start').item.json.id }}"}]},
                "includeOtherFields":true}}
        ]),
        json!({
            "Start":{"main":[[{"node":"Route","type":"main","index":0},{"node":"Merge","type":"main","index":1}]]},
            "Route":{"main":[[{"node":"Left","type":"main","index":0}],[{"node":"Right","type":"main","index":0}]]},
            "Left":{"main":[[{"node":"Merge","type":"main","index":0}]]},
            "Right":{"main":[[{"node":"Merge","type":"main","index":0}]]},
            "Merge":{"main":[[{"node":"After","type":"main","index":0}]]}
        }),
    );
    for order in ["v0", "v1"] {
        let mut flow = flow.clone();
        flow["settings"] = json!({"executionOrder":order});
        let rows = node_rows(
            &flow,
            "After",
            &[json!({"v":1,"id":"A"}), json!({"v":2,"id":"B"})],
        )
        .await;
        let seen: Vec<&str> = rows
            .iter()
            .map(|r| r["json"]["seen"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(seen, vec!["A", "B", "A", "B"], "order {order}");
    }
}

/// 同一个上游跑两次喂给中间节点、再合流：每一行仍然回到各自那次运行的行。
#[tokio::test]
async fn merge_traces_rows_through_a_node_that_ran_twice() {
    let flow = p0_flow(
        json!([
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            {"name":"Route","type":"n8n-nodes-base.if","parameters":{"conditions":number_rule("={{ $json.v }}","equals",1.)}},
            {"name":"Left","type":"n8n-nodes-base.noOp"},
            {"name":"Right","type":"n8n-nodes-base.noOp"},
            {"name":"Pass","type":"n8n-nodes-base.noOp"},
            {"name":"Merge","type":"n8n-nodes-base.merge","parameters":{"mode":"append","numberInputs":2}},
            {"name":"First","type":"n8n-nodes-base.limit","parameters":{"maxItems":1}},
            {"name":"After","type":"n8n-nodes-base.set","parameters":{
                "assignments":{"assignments":[{"id":"q","name":"seen","type":"string",
                    "value":"={{ $('Start').item.json.id }}"}]},
                "includeOtherFields":true}}
        ]),
        json!({
            "Start":{"main":[[{"node":"Route","type":"main","index":0},{"node":"Merge","type":"main","index":1}]]},
            "Route":{"main":[[{"node":"Left","type":"main","index":0}],[{"node":"Right","type":"main","index":0}]]},
            "Left":{"main":[[{"node":"Pass","type":"main","index":0}]]},
            "Right":{"main":[[{"node":"Pass","type":"main","index":0}]]},
            "Pass":{"main":[[{"node":"Merge","type":"main","index":0}]]},
            "Merge":{"main":[[{"node":"First","type":"main","index":0}]]},
            "First":{"main":[[{"node":"After","type":"main","index":0}]]}
        }),
    );
    for order in ["v0", "v1"] {
        let mut flow = flow.clone();
        flow["settings"] = json!({"executionOrder":order});
        let rows = node_rows(
            &flow,
            "After",
            &[json!({"v":1,"id":"A"}), json!({"v":2,"id":"B"})],
        )
        .await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["json"]["seen"], "A", "order {order}");
    }
}

/// 只连 Merge 的输入 1：空着的端口 0 不能把端口 1 的来源挤到下标 0 上。
#[tokio::test]
async fn merge_with_only_the_second_input_connected_keeps_the_port_index() {
    let flow = p0_flow(
        json!([
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            {"name":"Merge","type":"n8n-nodes-base.merge","parameters":{"mode":"append","numberInputs":2}},
            {"name":"After","type":"n8n-nodes-base.set","parameters":{
                "assignments":{"assignments":[{"id":"q","name":"seen","type":"string",
                    "value":"={{ $('Start').item.json.id }}"}]},
                "includeOtherFields":true}}
        ]),
        json!({
            "Start":{"main":[[{"node":"Merge","type":"main","index":1}]]},
            "Merge":{"main":[[{"node":"After","type":"main","index":0}]]}
        }),
    );
    let rows = node_rows(&flow, "After", &[json!({"id":"A"})]).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["json"]["seen"], "A");
}

/// Aggregate 把 N 行收成 1 行：n8n 会把 N 个来源都写进 pairedItem，引用源节点
/// 就变成多解，必须报歧义，而不是安静地拿第一行。
#[tokio::test]
async fn aggregate_reports_ambiguous_source_instead_of_the_first_row() {
    let flow = p0_flow(
        json!([
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            {"name":"Agg","type":"n8n-nodes-base.aggregate","parameters":{
                "aggregate":"aggregateAllItemData","destinationFieldName":"data"}},
            {"name":"After","type":"n8n-nodes-base.set","parameters":{
                "assignments":{"assignments":[{"id":"q","name":"seen","type":"string",
                    "value":"={{ $('Start').item.json.id }}"}]},
                "includeOtherFields":true}}
        ]),
        json!({
            "Start":{"main":[[{"node":"Agg","type":"main","index":0}]]},
            "Agg":{"main":[[{"node":"After","type":"main","index":0}]]}
        }),
    );
    let result = run(
        &flow,
        "Start",
        &[json!({"id":"A"}), json!({"id":"B"})],
        &HashMap::new(),
        "1",
    )
    .await;
    let message = result["error"]["message"].as_str().unwrap_or("");
    assert!(message.contains("ambiguous"), "{message}");
    assert!(message.contains("Start"), "{message}");
}

/// 同一个输出连到同一个 Merge 的两个输入端口是合法的；完全重复的连线仍然拒绝。
#[test]
fn same_output_may_feed_two_input_ports_of_one_merge() {
    let flow = p0_flow(
        json!([
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            {"name":"Merge","type":"n8n-nodes-base.merge","parameters":{"mode":"append","numberInputs":2}}
        ]),
        json!({
            "Start":{"main":[[
                {"node":"Merge","type":"main","index":0},
                {"node":"Merge","type":"main","index":1}
            ]]}
        }),
    );
    assert!(crate::engine::validate(&flow).is_ok());

    let duplicate = p0_flow(
        json!([
            {"name":"Start","type":"n8n-nodes-base.manualTrigger"},
            {"name":"Merge","type":"n8n-nodes-base.merge","parameters":{"mode":"append","numberInputs":2}}
        ]),
        json!({
            "Start":{"main":[[
                {"node":"Merge","type":"main","index":0},
                {"node":"Merge","type":"main","index":0}
            ]]}
        }),
    );
    let error = crate::engine::validate(&duplicate).unwrap_err();
    assert!(error.contains("duplicate connection"), "{error}");
}
