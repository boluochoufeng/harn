//! Preserves native option identity when a semantic shortcut would be ambiguous.

use harn_protocol::{
    ApprovalDecision as D, ApprovalOption as OptionEntry, ApprovalOptionKind as Kind,
    ApprovalResolution,
};

/// Prefers a one-time grant, leaving dangerous or permanent choices unaccented.
pub(crate) fn primary(options: &[OptionEntry]) -> Option<usize> {
    options.iter().position(|o| o.kind == Kind::AllowOnce)
}

/// Encodes a shortcut only if it identifies one native option.
pub(crate) fn choice(options: &[OptionEntry], option: &OptionEntry, reason: &str) -> D {
    if !options
        .iter()
        .any(|o| o.kind == option.kind && o.option_id != option.option_id)
    {
        match option.kind {
            Kind::AllowOnce => return D::AllowOnce,
            Kind::AllowSession => return D::AllowSession,
            Kind::DenyOnce => {
                return D::Deny {
                    reason: (!reason.trim().is_empty()).then(|| reason.trim().to_owned()),
                };
            }
            _ => {}
        }
    }
    D::SelectOption {
        option_id: option.option_id.clone(),
    }
}

/// Distinguishes confirmed grants from outcomes with no known grant or denial.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Audit {
    /// Records a known authorization.
    Approved,
    /// Records a refusal including native permanent denials.
    Denied,
    /// Records an option which ended the turn.
    Cancelled,
    /// Lacks the original option needed to classify a selection.
    Native,
    /// Records a resolution with no user decision.
    Resolved,
}

/// Restores the native outcome using only options from the matching request.
pub(crate) fn audit<'a>(
    resolution: &'a ApprovalResolution,
    options: &[OptionEntry],
) -> (Audit, &'a str) {
    use Audit::*;
    let ApprovalResolution::User { decision } = resolution else {
        return (Resolved, "Provider");
    };
    match decision {
        D::Deny { reason } => (Denied, reason.as_deref().unwrap_or_default()),
        D::AllowOnce => (Approved, "Once"),
        D::AllowSession => (Approved, "Session"),
        D::SelectOption { option_id } => match options
            .iter()
            .find(|o| &o.option_id == option_id)
            .map(|o| &o.kind)
        {
            Some(Kind::DenyOnce) => (Denied, "Once"),
            Some(Kind::DenyAlways) => (Denied, "Always"),
            Some(Kind::CancelTurn) => (Cancelled, "Turn"),
            Some(Kind::AllowOnce) => (Approved, "Once"),
            Some(Kind::AllowSession) => (Approved, "Session"),
            Some(Kind::AllowAlways) => (Approved, "Always"),
            _ => (Native, ""),
        },
        _ => (Resolved, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_duplicate_kinds_and_audits_native_denials() {
        let opts: Vec<_> = [
            Kind::DenyAlways,
            Kind::AllowOnce,
            Kind::AllowAlways,
            Kind::CancelTurn,
            Kind::DenyOnce,
            Kind::AllowSession,
            Kind::AllowSession,
        ]
        .into_iter()
        .enumerate()
        .map(|(i, kind)| OptionEntry {
            option_id: i.to_string(),
            label: String::new(),
            kind,
        })
        .collect();
        assert_eq!(primary(&opts), Some(1));
        assert_eq!(choice(&opts, &opts[1], ""), D::AllowOnce);
        assert_eq!(choice(&opts[..6], &opts[5], ""), D::AllowSession);
        assert_eq!(
            choice(&opts, &opts[4], " why "),
            D::Deny {
                reason: Some("why".into())
            }
        );
        for (i, outcome) in [
            (0, Audit::Denied),
            (2, Audit::Approved),
            (3, Audit::Cancelled),
            (5, Audit::Approved),
            (6, Audit::Approved),
        ] {
            let decision = choice(&opts, &opts[i], "ignored");
            assert_eq!(
                decision,
                D::SelectOption {
                    option_id: i.to_string()
                }
            );
            let r = ApprovalResolution::User { decision };
            assert_eq!(audit(&r, &opts).0, outcome);
            assert_eq!(audit(&r, &[]).0, Audit::Native);
        }
    }
}
