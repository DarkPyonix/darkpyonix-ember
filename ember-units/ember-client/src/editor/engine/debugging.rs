//! Debugging in the session core: [`crate::editor::debugger::DebugState`] decides, this module executes
//! what it returns and routes the requests of the extension host's `MainThreadDebugService`.

use crate::editor_conn::actors::generated::main_thread_debug_service as actor;
use crate::editor_conn::actors::{Ctx, Outcome};
use crate::editor_conn::debug::DapMessage;
use crate::editor_conn::exthost;
use crate::editor_conn::rpc::Reply;
use serde_json::Value;
use std::collections::BTreeMap;

use super::{is_missing_file, Effect, Pending, ReadPurpose, SessionCore, SessionUpdate, Token};
use crate::editor::debugger::hover::{provided_expression, NOT_AVAILABLE};
use crate::editor::debugger::{DebugRequest, DebugState, DebugUpdate, Env, Out, Provider};
use crate::editor::registry::KindTag;

/// A debug hover waiting for the `EvaluatableExpressionProvider`s of its document
/// (`getEvaluatableExpressionAtPosition`: `Promise.all` over the ordered providers).
pub(super) struct EvalAsk {
    request: DebugRequest,
    /// The hovered line, for an answer that gives a range without an expression.
    line_text: String,
    /// One slot per provider, best first: `None` until it answered, then its answer if any.
    answers: Vec<Option<Option<Value>>>,
    tokens: Vec<Token>,
}

fn empty() -> Outcome {
    Outcome::Reply(Reply::Empty)
}

impl SessionCore {
    /// What a debug request may need from the rest of the session.
    fn debug_env(&self) -> Env {
        let active_file = self
            .active
            .as_ref()
            .and_then(|key| self.docs.get(key))
            .map(|doc| doc.uri.path.clone());
        let on_task_errors = crate::editor::debugger::OnTaskErrors::from_setting(
            self.settings.as_ref().and_then(|s| s.value("debug.onTaskErrors", None)).as_ref(),
        );
        let error_markers = self.diagnostics.error_count(2);
        let task_variables = self.task_variables.clone();
        Env { active_file, on_task_errors, error_markers, task_variables }
    }

    /// The values of `${taskVar:<name>}` the window's tasks captured (FR-L31.42), for the launch
    /// configurations that start from now on.
    pub(super) fn on_task_variables(&mut self, variables: BTreeMap<String, String>) {
        self.task_variables = variables;
    }

    /// The problems a task's problem matchers found (FR-L31.42): `$changeMany` of `owner`, from the
    /// window instead of the extension host, as Code-OSS's task system writes the marker service.
    pub(super) fn on_task_markers(&mut self, owner: &str, entries: Vec<(crate::editor_conn::uri::UriComponents, Option<Vec<crate::editor_conn::exthost::MarkerData>>)>) {
        let keys = self.diagnostics.change_many(owner, entries);
        self.touched.extend(keys);
        self.ui(SessionUpdate::Problems { problems: self.diagnostics.problems() });
    }

    /// Run `f` on the debug state at the current time and execute what it returns.
    fn with_debug(&mut self, f: impl FnOnce(&mut DebugState) -> Vec<Out>) {
        self.debug.set_now(self.now);
        let outs = f(&mut self.debug);
        self.apply_debug(outs);
    }

    fn apply_debug(&mut self, outs: Vec<Out>) {
        for o in outs {
            match o {
                Out::Rpc(call) => self.rpc(call),
                Out::RpcWith(call, pending) => {
                    let _token: Token = self.rpc_with(call, Pending::Debug(pending));
                }
                Out::Respond { req, result } => self.respond(req, result),
                Out::Ui(update) => self.ui(SessionUpdate::Debug(update)),
                Out::ReadLaunchJson { uri, start } => self.out.push(Effect::ReadFile {
                    uri,
                    purpose: ReadPurpose::LaunchJson { start },
                }),
            }
        }
    }

    pub(super) fn on_debug_request(&mut self, request: DebugRequest) {
        let hover_at = match &request {
            DebugRequest::Hover { id, uri, line, pointer_column, .. } => Some((*id, uri.key(), *line, *pointer_column)),
            _ => None,
        };
        if let Some((id, key, line, pointer_column)) = hover_at {
            // A newer hover replaces one still waiting for its expression.
            let stale: Vec<Token> = self.eval_asks.drain().flat_map(|(_, ask)| ask.tokens).collect();
            self.cancel(stale);
            let asked = self.docs.get(&key).map(|doc| {
                let handles: Vec<i64> = self
                    .registry
                    .matching(KindTag::EvaluatableExpression, &doc.uri, &doc.language_id)
                    .iter()
                    .map(|p| p.handle)
                    .collect();
                let line_text = doc.line(line.saturating_sub(1)).unwrap_or("").to_owned();
                (doc.uri.clone(), handles, line_text)
            });
            if let Some((doc_uri, handles, line_text)) = asked.filter(|(_, handles, _)| !handles.is_empty()) {
                let pos = exthost::Position { line_number: line, column: pointer_column };
                let mut tokens = Vec::new();
                for (order, handle) in handles.iter().enumerate() {
                    let call = exthost::provide_evaluatable_expression(*handle, &doc_uri, pos);
                    tokens.push(self.rpc_with(call, Pending::EvaluatableExpression { hover: id, order }));
                }
                let answers = vec![None; handles.len()];
                self.eval_asks.insert(id, EvalAsk { request, line_text, answers, tokens });
                return;
            }
        }
        let env = self.debug_env();
        self.with_debug(|d| d.request(request, &env));
    }

    /// A provider answered debug hover `hover`. Once every provider has, the first answer in
    /// their order gives the expression and the hover goes on with it; with no answer there is
    /// no expression (the word rule is not tried when providers exist), and the window shows the
    /// language hover. A provider that failed counts as no answer.
    pub(super) fn on_evaluatable_expression(&mut self, hover: u64, order: usize, result: Result<Value, String>) {
        let Some(ask) = self.eval_asks.get_mut(&hover) else { return };
        if let Some(slot) = ask.answers.get_mut(order) {
            *slot = Some(result.ok().filter(|v| !v.is_null()));
        }
        if ask.answers.iter().any(Option::is_none) {
            return;
        }
        let Some(ask) = self.eval_asks.remove(&hover) else { return };
        let line_text = ask.line_text;
        let found = ask
            .answers
            .into_iter()
            .flatten()
            .flatten()
            .find_map(|dto| provided_expression(&dto, &line_text));
        let DebugRequest::Hover { id, session, frame_id, uri, pointer_column, .. } = ask.request else {
            return;
        };
        let Some(found) = found else {
            self.ui(SessionUpdate::Debug(DebugUpdate::Evaluated {
                id,
                session,
                result: Err(NOT_AVAILABLE.to_owned()),
            }));
            return;
        };
        self.ui(SessionUpdate::Debug(DebugUpdate::HoverExpression {
            id,
            expression: found.expression.clone(),
            start_line: found.start_line,
            start_column: found.start_column,
            end_line: found.end_line,
            end_column: found.end_column,
        }));
        let request = DebugRequest::Hover {
            id,
            session,
            frame_id,
            uri,
            line: found.start_line,
            column: found.start_column,
            pointer_column,
            expression: Some(found.expression),
        };
        let env = self.debug_env();
        self.with_debug(|d| d.request(request, &env));
    }

    pub(super) fn on_debug_reply(
        &mut self,
        pending: crate::editor::debugger::Pending,
        result: Result<Value, String>,
    ) {
        self.with_debug(|d| d.on_reply(pending, result));
    }

    pub(super) fn on_launch_json_read(&mut self, start: u64, result: Result<Vec<u8>, String>) {
        let result = match result {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if is_missing_file(&e) => Ok(None),
            Err(e) => Err(e),
        };
        self.with_debug(|d| d.on_launch_json(start, result));
    }

    pub(super) fn debug_tick(&mut self) {
        let now = self.now;
        let outs = self.debug.tick(now);
        self.apply_debug(outs);
    }
}

impl actor::DebugService for SessionCore {
    fn register_debug_types(&mut self, _cx: &Ctx, args: actor::RegisterDebugTypesArgs) -> Outcome {
        self.debug.register_types(args.debug_types);
        empty()
    }

    fn session_cached(&mut self, _cx: &Ctx, args: actor::SessionCachedArgs) -> Outcome {
        self.debug.session_cached(args.session_id);
        empty()
    }

    fn accept_da_message(&mut self, _cx: &Ctx, args: actor::AcceptDAMessageArgs) -> Outcome {
        match DapMessage::from_value(&args.message) {
            Ok(message) => self.with_debug(|d| d.on_dap(args.handle, message)),
            Err(e) => tracing::warn!(
                "ember-editor: cannot decode a message of debug adapter {}: {e}",
                args.handle
            ),
        }
        empty()
    }

    fn accept_da_error(&mut self, _cx: &Ctx, args: actor::AcceptDAErrorArgs) -> Outcome {
        self.with_debug(|d| d.on_da_error(args.handle, &args.name, &args.message));
        empty()
    }

    fn accept_da_exit(&mut self, _cx: &Ctx, args: actor::AcceptDAExitArgs) -> Outcome {
        self.with_debug(|d| d.on_da_exit(args.handle, args.code));
        empty()
    }

    fn register_debug_configuration_provider(
        &mut self,
        _cx: &Ctx,
        args: actor::RegisterDebugConfigurationProviderArgs,
    ) -> Outcome {
        self.debug.register_provider(Provider {
            handle: args.handle,
            debug_type: args.r#type,
            trigger_kind: args.trigger_kind.as_i64().unwrap_or(1),
            has_provide: args.has_provide_method,
            has_resolve: args.has_resolve_method,
            has_resolve2: args.has_resolve2_method,
        });
        empty()
    }

    fn register_debug_adapter_descriptor_factory(
        &mut self,
        _cx: &Ctx,
        args: actor::RegisterDebugAdapterDescriptorFactoryArgs,
    ) -> Outcome {
        self.debug.register_factory(args.r#type, args.handle);
        empty()
    }

    fn unregister_debug_configuration_provider(
        &mut self,
        _cx: &Ctx,
        args: actor::UnregisterDebugConfigurationProviderArgs,
    ) -> Outcome {
        self.debug.unregister_provider(args.handle);
        empty()
    }

    fn unregister_debug_adapter_descriptor_factory(
        &mut self,
        _cx: &Ctx,
        args: actor::UnregisterDebugAdapterDescriptorFactoryArgs,
    ) -> Outcome {
        self.debug.unregister_factory(args.handle);
        empty()
    }

    /// Answered when the adapter answered `launch`, or when the start was cancelled or failed.
    fn start_debugging(&mut self, cx: &Ctx, args: actor::StartDebuggingArgs) -> Outcome {
        let env = self.debug_env();
        let req = cx.req;
        self.with_debug(|d| {
            d.ext_start_debugging(req, args.folder, args.name_or_config, &args.options, &env)
        });
        Outcome::Deferred
    }

    fn stop_debugging(&mut self, cx: &Ctx, args: actor::StopDebuggingArgs) -> Outcome {
        let req = cx.req;
        self.with_debug(|d| d.ext_stop_debugging(req, args.session_id));
        Outcome::Deferred
    }

    fn set_debug_session_name(
        &mut self,
        _cx: &Ctx,
        args: actor::SetDebugSessionNameArgs,
    ) -> Outcome {
        self.with_debug(|d| d.ext_set_session_name(&args.id, args.name));
        empty()
    }

    fn custom_debug_adapter_request(
        &mut self,
        cx: &Ctx,
        args: actor::CustomDebugAdapterRequestArgs,
    ) -> Outcome {
        let req = cx.req;
        self.with_debug(|d| d.ext_custom_request(req, &args.id, &args.command, args.args));
        Outcome::Deferred
    }

    fn get_debug_protocol_breakpoint(
        &mut self,
        cx: &Ctx,
        args: actor::GetDebugProtocolBreakpointArgs,
    ) -> Outcome {
        let req = cx.req;
        self.with_debug(|d| d.ext_protocol_breakpoint(req, &args.id, &args.breakpoin_id));
        Outcome::Deferred
    }

    fn append_debug_console(&mut self, _cx: &Ctx, args: actor::AppendDebugConsoleArgs) -> Outcome {
        self.with_debug(|d| d.ext_append_console(args.value));
        empty()
    }

    fn register_breakpoints(&mut self, _cx: &Ctx, args: actor::RegisterBreakpointsArgs) -> Outcome {
        self.with_debug(|d| d.register_breakpoints(&args.breakpoints));
        empty()
    }

    fn unregister_breakpoints(
        &mut self,
        _cx: &Ctx,
        args: actor::UnregisterBreakpointsArgs,
    ) -> Outcome {
        let mut ids = args.breakpoint_ids;
        ids.extend(args.function_breakpoint_ids);
        self.with_debug(|d| d.unregister_breakpoints(&ids));
        empty()
    }
}
