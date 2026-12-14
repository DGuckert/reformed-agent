impl AgentLoop {
    /// After a lossless compaction, ask the session's model, without tools,
    /// for a summary to replace the heuristic one under the same header. Any
    /// failure keeps the heuristic summary; nothing is retried. With a spend
    /// cap set no call is made, so the summary can neither spend nor block.
    /// An interrupt abandons the request at once.
    async fn finish_lossless_compaction(&self, ctx: &mut ContextManager) {
        use crate::context::lossless::summary;

        let Some(pending) = ctx.take_lossless_pending() else {
            return;
        };
        if self.config.max_cost_usd.is_some() {
            tracing::debug!("spend cap set; heuristic summary kept");
            return;
        }
        let (request, nonce) = summary::request(&pending.replaced);
        let target = self.attempt_runtime(None, &self.config.model);
        self.emit_status("lifecycle", "Writing a summary of the compacted turns.");
        let reply = tokio::time::timeout(
            summary::TIMEOUT,
            self.llm_provider.chat_completion(
                &request,
                &[],
                Some(summary::MAX_TOKENS),
                self.config.temperature,
                Some(&target.wire_model),
                target.extra_body.as_ref(),
            ),
        );
        let reply = tokio::select! {
            reply = reply => reply,
            () = self.interrupt.interrupted() => {
                tracing::debug!("summary request interrupted; heuristic summary kept");
                return;
            }
        };
        let text = match reply {
            Ok(Ok(response)) => response.message.content.unwrap_or_default(),
            Ok(Err(err)) => {
                tracing::warn!(error = %err, "summary request failed; heuristic summary kept");
                return;
            }
            Err(_) => {
                tracing::warn!("summary request timed out; heuristic summary kept");
                return;
            }
        };
        match summary::accept(&text, &nonce) {
            Some(body) if summary::rewrite(ctx.get_messages_mut(), pending.at, &body) => {
                tracing::debug!("summary written by the model");
            }
            _ => tracing::warn!("summary reply rejected; heuristic summary kept"),
        }
    }
}
