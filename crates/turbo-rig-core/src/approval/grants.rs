use super::{ApprovalAction, Inner, Permit, State, ToolIdentity};
use crate::CallId;
use crate::config::{Grant, Permissions, SettingsPatch};
use crate::{AppError, Scope};

pub(super) fn matches(grant: &Grant, identity: &ToolIdentity) -> bool {
    grant.source_kind == identity.source_kind.as_str()
        && grant.source_id == identity.source_id
        && grant.source_fingerprint == identity.source_fingerprint
        && match &grant.tool {
            Some(name) => {
                name == &identity.name
                    && grant.schema_fingerprint.as_ref() == Some(&identity.schema_fingerprint)
            }
            None => grant.schema_fingerprint.is_none(),
        }
}
impl Inner {
    pub(super) fn persist(
        &self,
        state: &mut State,
        id: &CallId,
        permit: &Permit,
        action: ApprovalAction,
    ) -> Result<Scope, AppError> {
        let identity = &permit.proposal.identity;
        let scope = match action {
            ApprovalAction::AllowTool(s)
            | ApprovalAction::AllowSource(s)
            | ApprovalAction::AllowEverything(s) => s,
            _ => return Err(AppError::InvalidProposal),
        };
        // Read the selected scope, not merged settings: never copy project grants into global state.
        let mut permissions: Permissions =
            self.store.permissions(scope, state.snapshot.generation)?;
        match action {
            ApprovalAction::AllowEverything(_) => permissions.dangerous = true,
            ApprovalAction::AllowTool(_) | ApprovalAction::AllowSource(_) => {
                let tool = matches!(action, ApprovalAction::AllowTool(_));
                let grant = Grant {
                    source_kind: identity.source_kind.as_str().into(),
                    source_id: identity.source_id.clone(),
                    tool: tool.then(|| identity.name.clone()),
                    source_fingerprint: identity.source_fingerprint.clone(),
                    schema_fingerprint: tool.then(|| identity.schema_fingerprint.clone()),
                };
                if !permissions.grants.contains(&grant) {
                    permissions.grants.push(grant);
                }
            }
            _ => return Err(AppError::InvalidProposal),
        }
        let authorize = || {
            let pending = state.pending.get(id).ok_or(AppError::InvalidProposal)?;
            if pending.permit.revision != permit.revision
                || pending.permit.proposal != permit.proposal
                || self.valid_permit(state, &pending.permit).is_err()
                || tokio::time::Instant::now() >= pending.deadline
                || pending.cancel.is_cancelled()
                || pending.reply.is_closed()
            {
                return Err(AppError::InvalidProposal);
            }
            Ok(())
        };
        state.snapshot = self.store.save_authorized(
            scope,
            SettingsPatch {
                permissions: Some(permissions),
                ..Default::default()
            },
            state.snapshot.generation,
            authorize,
        )?;
        // Project saves intentionally suspend trust. A separate full-digest review is required.
        Ok(scope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Fingerprint, approval::SourceKind};
    use proptest::prelude::*;
    proptest! {
        #[test]
        fn tool_grants_require_every_identity_component(suffix in "[a-z]{1,32}", component in 0..5usize) {
            let mut identity = ToolIdentity { source_kind: SourceKind::Mcp, source_id: "server".into(), name: "tool".into(), source_fingerprint: Fingerprint("source".into()), schema_fingerprint: Fingerprint("schema".into()) };
            let grant = Grant { source_kind: "mcp".into(), source_id: identity.source_id.clone(), tool: Some(identity.name.clone()), source_fingerprint: identity.source_fingerprint.clone(), schema_fingerprint: Some(identity.schema_fingerprint.clone()) };
            prop_assert!(matches(&grant, &identity));
            match component {
                0 => identity.source_kind = SourceKind::Builtin,
                1 => identity.source_id.push_str(&suffix),
                2 => identity.name.push_str(&suffix),
                3 => identity.source_fingerprint.0.push_str(&suffix),
                _ => identity.schema_fingerprint.0.push_str(&suffix),
            }
            prop_assert!(!matches(&grant, &identity));
        }
        #[test]
        fn source_grant_covers_future_tools_not_other_endpoints(name in "[a-z]{1,32}", schema in "[a-z]{1,32}") {
            let mut identity = ToolIdentity { source_kind: SourceKind::Mcp, source_id: "server".into(), name, source_fingerprint: Fingerprint("endpoint".into()), schema_fingerprint: Fingerprint(schema) };
            let grant = Grant { source_kind: "mcp".into(), source_id: "server".into(), tool: None, source_fingerprint: Fingerprint("endpoint".into()), schema_fingerprint: None };
            prop_assert!(matches(&grant, &identity));
            identity.source_fingerprint.0.push_str("-changed");
            prop_assert!(!matches(&grant, &identity));
        }
    }
}
