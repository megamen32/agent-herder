//! Effect of a merged listing: read every target owner, page each answer,
//! and merge. The per-answer decisions and the final shape are pure and live in
//! `route_assemble`; this file keeps only the reads, the paging calls and the
//! registry maintenance that touch I/O.
use super::route_assemble::{
    finish_listing, fleet_read_unavailable, merge_rows, paged_answer, source_complete,
};
use super::route_decide::FanoutPlan;
use super::*;

impl MultiOwner {
    pub(super) async fn fanout(
        &self,
        plan: FanoutPlan,
        args: &Map<String, Value>,
        request: CallToolRequestParams,
        mut ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let FanoutPlan {
            field,
            indexed,
            paged,
            targets,
        } = plan;
        if field == "sessions" {
            ctx.extensions.insert(herder::mcp::transport::FleetSnapshot);
        }
        let mut source_request = request.clone();
        if paged && let Some(arguments) = source_request.arguments.as_mut() {
            arguments.remove("cursor");
        }
        let mut rows = Vec::new();
        let mut sources = Vec::new();
        let mut complete = true;
        let mut total_hits = 0u64;
        let mut has_more = false;
        let reads = targets.into_iter().map(|index| {
            let binding = &self.bindings[index];
            let call = binding
                .server
                .call_tool(source_request.clone(), ctx.clone());
            async move { (index, call.await) }
        });
        let mut failed_sources = Vec::new();
        'owners: for (index, result) in futures_util::future::join_all(reads).await {
            let binding = &self.bindings[index];
            let result = match result {
                Ok(CallToolResponse::Complete(result)) => result,
                _ if field == "sessions" => {
                    complete = false;
                    if let Some(source) = owner_fleet::unavailable_source(
                        binding,
                        Some(&json!({"code":"source_unavailable"})),
                    ) {
                        failed_sources.push(source);
                    }
                    continue;
                }
                Err(error) => return Err(error),
                _ => return Err(unavailable()),
            };
            if result.is_error == Some(true) {
                if let Some(source) =
                    owner_fleet::unavailable_source(binding, result.structured_content.as_ref())
                {
                    complete = false;
                    failed_sources.push(source);
                    continue;
                }
                return Ok(result.into());
            }
            let Some(mut data) = result.structured_content else {
                return Err(unavailable());
            };
            if paged {
                let mut count = 0;
                while let Some(cursor) = data["next_cursor"].as_str().map(str::to_owned) {
                    count += 1;
                    if count > 41 {
                        return Ok(denied("invalid_cursor"));
                    }
                    let mut next = source_request.clone();
                    next.arguments
                        .get_or_insert_default()
                        .insert("cursor".into(), json!(cursor));
                    let CallToolResponse::Complete(result) =
                        binding.server.call_tool(next, ctx.clone()).await?
                    else {
                        return Err(unavailable());
                    };
                    if result.is_error == Some(true) {
                        if let Some(source) = owner_fleet::unavailable_source(
                            binding,
                            result.structured_content.as_ref(),
                        ) {
                            complete = false;
                            failed_sources.push(source);
                            continue 'owners;
                        }
                        return Ok(result.into());
                    }
                    let Some(next) = result.structured_content else {
                        return Err(unavailable());
                    };
                    let Some(items) = next[field].as_array() else {
                        return Err(unavailable());
                    };
                    let Some(all) = data[field].as_array_mut() else {
                        return Err(unavailable());
                    };
                    all.extend(items.iter().cloned());
                    data["next_cursor"] = next["next_cursor"].clone();
                    data["complete"] = next["complete"].clone();
                }
            }
            super::super::registry_cleanup::maintain(binding, &mut data, &ctx, field, args).await;
            let Some(items) = data.get(field).and_then(Value::as_array) else {
                return Err(unavailable());
            };
            let item_count = items.len();
            merge_rows(&mut rows, items);
            complete &= source_complete(&data, binding.adapter_available, paged && field == "hits");
            total_hits += data.get("total_hits").and_then(Value::as_u64).unwrap_or(0);
            has_more |= data.get("has_more") == Some(&Value::Bool(true));
            if let Some(object) = data.as_object_mut() {
                object.remove(field);
                object.insert(format!("{field}_count"), json!(item_count));
            }
            sources.push(json!({"instance_ref":binding.instance.instance_id,"result":data}));
        }
        if field != "sessions" && sources.is_empty() && !failed_sources.is_empty() {
            return Ok(fleet_read_unavailable(&failed_sources));
        }
        sources.extend(failed_sources);
        super::super::chat_registry::project(&self.bindings, field, args, &mut rows, &mut sources);
        let costs = |value: &mut Value| {
            if field == "sessions" && args.get("cursor").is_none_or(Value::is_null)
                && let Some(days @ (1 | 7)) = args.get("cost_days").and_then(Value::as_u64)
            {
                herder::adapters::worker_usage::jobs::attach(value, &rows, days as u8);
            }
        };
        if paged {
            return match paged_answer(
                field,
                args,
                &rows,
                &sources,
                complete,
                &self.primary().policy.principal.0,
            ) {
                Ok(mut value) => { costs(&mut value); Ok(CallToolResult::structured(value).into()) },
                Err(code) => Ok(denied(code)),
            };
        }
        let mut value = finish_listing(
            field, indexed, args, &rows, &sources, complete, has_more, total_hits,
        );
        costs(&mut value);
        Ok(CallToolResult::structured(value).into())
    }
}
