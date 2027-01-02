//! Direct plumbing merges. The caller never supplies its identity or turn origin.
use super::*;

#[derive(Clone)]
pub struct LeadAttempt {
    pub agent_id: Option<i64>,
    pub agent_name: Option<String>,
    pub session_id: SessionId,
    pub repo: String,
    pub number: Option<i64>,
    pub head_sha: String,
    pub base: String,
    pub reason: String,
}

/// The process generation spans many turns. State transitions invalidate a call, as
/// do main prompt boundaries with no visible state change.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Turn {
    generation: u64,
    turn_seq: u64,
    state_seq: u64,
    handoff_at: Option<i64>,
    self_handoff_at: Option<i64>,
}

fn audit_line(text: &str) -> String {
    plain(text).chars().map(|c| if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') { ' ' } else { c }).collect()
}

impl LeadAttempt {
    // Bound even malformed inputs in the audit. clip adds an ellipsis on overflow,
    // so an overlong value cannot turn into a valid argument by truncation.
    fn new(caller: SessionId, agent: Option<&agents::Agent>, args: &Value) -> Self {
        let text = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("");
        Self {
            agent_id: agent.map(|a| a.id),
            agent_name: agent.map(|a| a.name.clone()),
            session_id: caller,
            repo: clip(text("repo").trim(), 201),
            number: args.get("number").and_then(Value::as_i64),
            head_sha: clip(text("head_sha"), 40),
            base: clip(text("base"), 255),
            reason: clip(text("reason").trim(), 240),
        }
    }

    fn validate(&self, args: &Value) -> anyhow::Result<u64> {
        let object = args.as_object().context("arguments must be an object")?;
        anyhow::ensure!(object.keys().all(|k| matches!(k.as_str(), "repo" | "number" | "head_sha" | "base" | "reason")),
            "merge_pr accepts only repo, number, head_sha, base and reason");
        anyhow::ensure!(crate::pr::split_repo(&self.repo).is_some(), "repo must be OWNER/NAME");
        let number = self.number.filter(|n| (1..=1i64 << 53).contains(n)).context("number must be an integer from 1 through 2^53")?;
        anyhow::ensure!(crate::pr::sha_ok(&self.head_sha), "head_sha must be 40 lowercase hex digits");
        anyhow::ensure!((1..=255).contains(&self.base.len()) && !self.base.chars().any(|c| c.is_whitespace() || c.is_control())
            && plain(&self.base) == self.base, "base must be the exact target branch without whitespace or control characters");
        anyhow::ensure!((1..=240).contains(&self.reason.chars().count()) && !self.reason.chars().any(char::is_control)
            && audit_line(&self.reason) == self.reason, "reason must be one plain line of 1 to 240 characters");
        Ok(number as u64)
    }

    fn authorize(&self, hub: &Hub, agent: Option<&agents::Agent>, prov: Option<agents::Prov>) -> anyhow::Result<Turn> {
        let a = agent.context("merge_pr requires a named Lead agent")?;
        anyhow::ensure!(Some(a.id) == self.agent_id && agents::is_lead(a), "only a human-designated Lead agent may use merge_pr");
        anyhow::ensure!(a.merge_pr, "the owner must grant Merge plumbing PRs to this Lead agent");
        let (session, generation, turn_seq) = hub.live_session_run(self.session_id).context("merge_pr requires a live session")?;
        anyhow::ensure!(session.parent_id.is_none() && session.delegated_by.is_none(), "spawned sessions cannot use merge_pr");
        // Built-in workers may share the parent MCP connection. There is no caller identity within it.
        anyhow::ensure!(session.state == AgentState::Working, "merge_pr requires an active working turn");
        anyhow::ensure!(session.subagents == 0 && session.background == 0,
            "merge_pr unavailable while subagents or background tasks share this session");
        anyhow::ensure!(session.kind == a.kind, "merge_pr unavailable during a pending agent kind switch");
        if let Some(p) = prov {
            anyhow::ensure!(p.origin == Origin::Human, "merge_pr requires a human-origin turn (got {})", p.origin.as_str());
        }
        Ok(Turn {
            generation, turn_seq, state_seq: session.state_seq,
            handoff_at: a.handoff.as_ref().map(|h| h.at), self_handoff_at: a.self_handoff_at,
        })
    }

    async fn run(&self, hub: &Arc<Hub>, gh: &Arc<Gh>, number: u64, turn: Turn) -> anyhow::Result<MergeOutcome> {
        let _claim = PrClaim::take(hub, &self.repo, number)?;
        if let Some(card) = hub.store().open_pr(&self.repo, number)? {
            anyhow::bail!("card P{} is {}. Leave it for the human to merge there or have its poster withdraw it.",
                card.id, card.status.as_str());
        }
        if let Some(id) = hub.store().merged_pr_id(&self.repo, number)? {
            anyhow::bail!("card P{id} was already merged");
        }
        if let Some(id) = hub.store().challenged_pr(&self.repo, number, &self.head_sha)? {
            anyhow::bail!("the human asked for changes to this commit on card P{id}. Push a new commit or leave the merge to the human.");
        }
        let (owner, attempt) = (hub.clone(), self.clone());
        let outcome = checked_merge(gh, &self.repo, number, &self.head_sha, &self.base, None, move |_, _| {
            // A slow GitHub read must not carry a grant across revocation, a restart
            // or the arrival of unattended work. Never lift scheduled provenance here.
            let (agent, prov) = owner.agents().session_agent_prov(attempt.session_id);
            anyhow::ensure!(attempt.authorize(&owner, agent.as_ref(), prov)? == turn, "the calling turn changed or restarted");
            Ok(())
        }).await?;
        if let MergeOutcome::Merged(r) = &outcome {
            let mismatch = if r.base != self.base { Some("base branch differs from the requested base") }
                else if !same_pr(&r.url, &self.repo, number) { Some("URL differs from the requested pull request") }
                else if r.merge_commit.is_none() { Some("merge_commit is missing or invalid") }
                else { None };
            if let Some(why) = mismatch {
                return Ok(MergeOutcome::Failed(Ending::Unknown,
                    format!("GitHub reported a merge but the {why}. Inspect GitHub before retrying."), None, None));
            }
        }
        Ok(outcome)
    }
}

pub async fn lead_merge(hub: &Arc<Hub>, gh: Arc<Gh>, caller: SessionId, args: Value) -> anyhow::Result<Value> {
    let (agent, prov) = hub.agents().session_agent_prov(caller);
    let mut a = LeadAttempt::new(caller, agent.as_ref(), &args);
    let turn = a.authorize(hub, agent.as_ref(), prov);
    let target = a.validate(&args);
    // Validate the original arguments first. Never repair an invalid branch or SHA into a valid one.
    for field in [&mut a.repo, &mut a.head_sha, &mut a.base, &mut a.reason] {
        *field = audit_line(field);
    }
    let id = hub.store().begin_lead_merge(&a).context("merge refused: could not record the audit")?;
    let pid = hub.session(caller).and_then(|s| s.pid);
    // PEER is task-local. Capture it before spawning, and do the /proc lookup off the runtime.
    let peer = crate::mcp::PEER.try_with(|p| *p);
    // Finish and audit even if the MCP client disconnects while gh is running.
    let hub = hub.clone();
    tokio::spawn(async move {
        let result = async {
            // Only direct test fixtures can run without the MCP transport.
            if !cfg!(test) || peer.is_ok() {
                let peer = peer.ok().flatten();
                let port = hub.port();
                tokio::task::spawn_blocking(move || crate::mcp::own_processes(peer, port, pid))
                    .await?.map_err(anyhow::Error::msg)?;
            }
            anyhow::ensure!(hub.store().charge_lead_merge(id, now_ms())?, "merge_pr rate limit: six attempts per session per minute");
            let turn = turn?;
            let (agent, prov) = hub.agents().session_agent_prov(caller);
            anyhow::ensure!(a.authorize(&hub, agent.as_ref(), prov)? == turn, "the calling turn changed or restarted");
            a.run(&hub, &gh, target?, turn).await
        }.await;
        let (status, commit, detail) = match result {
            Ok(MergeOutcome::Merged(r)) => ("merged", r.merge_commit, None),
            // (Only for a merge Muster starts by itself, which this isn't.)
            Ok(MergeOutcome::Changed(_)) => ("refused", None, Some("the pull request changed before the merge".to_string())),
            Ok(MergeOutcome::Failed(ending, why, said, _)) => {
                let status = if ending == Ending::Unknown { "unknown" } else { "refused" };
                // The shared engine also gives the window instructions about its card.
                let why = why.trim_end_matches("; post the card again with that name")
                    .trim_end_matches("; Check again shows whether it merged").trim_end_matches("; Check again")
                    .replace("since it was posted", "since the supplied head_sha");
                let detail = match said { Some(s) => format!("{why}. {s}"), None => why };
                (status, None, Some(detail))
            }
            Err(e) => ("refused", None, Some(format!("{e:#}"))),
        };
        // Here and not where the tool answers: that may be gone by now.
        if status == "merged" && let Some(number) = a.number {
            crate::blocked::merged(&hub, caller, &a.repo, number).await;
            crate::unlisted::ended(&hub, &a.repo, number as u64);
        }
        let detail = detail.as_deref().map(audit_line);
        tracing::info!(audit_id=id, session_id=caller, agent_id=?a.agent_id, agent_name=?a.agent_name,
            repo=?a.repo, number=?a.number, head_sha=?a.head_sha, base=?a.base, reason=?a.reason,
            status, merge_commit=?commit, detail=?detail, "merge_pr");
        hub.store().finish_lead_merge(id, status, commit.as_deref(), detail.as_deref())
            .with_context(|| format!("merge_pr audit {id}: could not save {status} result. Check GitHub before retrying"))?;
        // Keep GitHub's full diagnostic locally. Never relay its bypass suggestions to a model.
        let detail = detail.map(|s| s.replace("--auto", "[removed]").replace("--admin", "[removed]"));
        Ok(json!({"audit_id":id, "status":status, "repo":a.repo, "number":a.number, "head_sha":a.head_sha,
            "base":a.base, "reason":a.reason, "merge_commit":commit, "detail":detail}))
    }).await.with_context(|| format!("merge_pr audit {id}: result unknown. Check GitHub before retrying"))?
}
