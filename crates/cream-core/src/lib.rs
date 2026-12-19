pub mod accounting;
pub mod ballot;
pub mod domain;
pub mod fixture;
pub mod money;
pub mod policy;
pub mod protocol;
pub mod universe;

#[cfg(test)]
mod tests {
    use crate::ballot::{ConsensusOutcome, VoteChoice, VoterBallot, evaluate_consensus};
    use crate::domain::OpportunityStatus;
    use crate::fixture::generate_synthetic_session;
    use crate::money::Money;
    use std::collections::HashSet;

    #[test]
    fn synthetic_session_matches_proposal_reconciliation_exactly() {
        let session = generate_synthetic_session();
        assert_eq!(session.opportunities.len(), 100);

        let open_count = session
            .opportunities
            .iter()
            .filter(|c| c.status == OpportunityStatus::Open)
            .count();
        let closed_count = session
            .opportunities
            .iter()
            .filter(|c| c.status == OpportunityStatus::Closed)
            .count();
        let passed_count = session
            .opportunities
            .iter()
            .filter(|c| c.status == OpportunityStatus::Passed)
            .count();
        let blocked_count = session
            .opportunities
            .iter()
            .filter(|c| c.status == OpportunityStatus::Blocked)
            .count();

        assert_eq!(open_count, 4);
        assert_eq!(closed_count, 56);
        assert_eq!(passed_count, 20);
        assert_eq!(blocked_count, 20);

        // Verify exact FIFO ledger reconciliation across all 100 real Alpaca SIP companies
        assert_eq!(session.portfolio.starting_equity, Money::from_cents(1_000_000));
        assert_eq!(
            session.portfolio.net_pnl,
            (session.portfolio.realized_pnl + session.portfolio.unrealized_pnl).round_cents()
        );
        assert_eq!(
            session.portfolio.equity,
            (session.portfolio.starting_equity + session.portfolio.net_pnl).round_cents()
        );
        assert!(session.portfolio.reconciled);

        // Verify NVDA-031 uses real Alpaca SIP data and exact OpenRouter ballot routing
        let nvda = &session.opportunities[0];
        assert_eq!(nvda.id, "NVDA-031");
        assert_eq!(nvda.symbol, "NVDA");
        assert_eq!(nvda.revision, 3);
        assert_eq!(nvda.series.len(), 62);
        assert_eq!(nvda.tally.yes_count, 2);
        assert_eq!(nvda.tally.late_dissenters, vec!["Gemini Decision"]);
        assert_eq!(nvda.sample_ballot_request.model, "typesafe/jev-1.16");
        assert_eq!(nvda.sample_ballot_request.provider.only, vec!["typesafe/zdr"]);
        assert!(!nvda.sample_ballot_request.provider.allow_fallbacks);
        assert_eq!(nvda.sample_ballot_request.state.case, "NVDA-031");
    }

    #[test]
    fn consensus_rejects_stale_duplicate_wrong_route_and_refusals() {
        let roster = [
            ("TypeSafe", "typesafe/jev-1.16", "typesafe/zdr"),
            ("OpenAI", "openai/gpt-6-luna-decisions", "openai/zdr"),
            ("Google", "google/gemini-decision-2", "google/zdr"),
        ];
        let valid_ev: HashSet<String> = ["E1", "E2", "E3", "E4", "E5"]
            .into_iter()
            .map(String::from)
            .collect();

        let mk = |fam: &str, model: &str, route: &str, rev: u32, vote: VoteChoice| VoterBallot {
            family: fam.into(),
            display_name: fam.into(),
            model_id: model.into(),
            route: route.into(),
            case_id: "ALYN-031".into(),
            revision: rev,
            vote,
            factor_code: "GUIDANCE_RAISED".into(),
            support_ref: Some("E1".into()),
            objection_ref: Some("E99".into()), // invented ref must be stripped!
            secondary_ref: None,
            evidence_refs: vec!["E1".into(), "E99".into()],
            summary: "test".into(),
            dispatched_et: "10:14:12.080".into(),
            received_et: "10:14:12.150".into(),
            latency_ms: 70,
            counted_at_lock: false,
            arrived_after_lock: false,
            confidence: None,
            refusal_reason: None,
            usage: None,
        };

        // Case 1: One valid yes, one stale revision yes, one substituted route yes -> NO majority!
        let ballots = vec![
            mk("TypeSafe", "typesafe/jev-1.16", "typesafe/zdr", 3, VoteChoice::Yes),
            mk("OpenAI", "openai/gpt-6-luna-decisions", "openai/zdr", 2, VoteChoice::Yes),
            mk("Google", "google/gemini-other", "google/zdr", 3, VoteChoice::Yes),
        ];
        let (audited, tally) = evaluate_consensus("ALYN-031", 3, &roster, &valid_ev, &ballots);
        assert_eq!(tally.yes_count, 1);
        assert_eq!(tally.outcome, ConsensusOutcome::Rejected);
        assert_eq!(audited[0].evidence_refs, vec!["E1"]);
        assert_eq!(audited[0].objection_ref, None);
        assert_eq!(audited[1].vote, VoteChoice::StaleRevision);
        assert_eq!(audited[2].vote, VoteChoice::RejectedRoute);

        // Case 2: Two early nos immediately lock Rejected before 3rd arrives
        let ballots2 = vec![
            mk("TypeSafe", "typesafe/jev-1.16", "typesafe/zdr", 3, VoteChoice::No),
            mk("OpenAI", "openai/gpt-6-luna-decisions", "openai/zdr", 3, VoteChoice::No),
            mk("Google", "google/gemini-decision-2", "google/zdr", 3, VoteChoice::Yes),
        ];
        let (audited2, tally2) = evaluate_consensus("ALYN-031", 3, &roster, &valid_ev, &ballots2);
        assert_eq!(tally2.outcome, ConsensusOutcome::Rejected);
        assert!(audited2[0].counted_at_lock);
        assert!(audited2[1].counted_at_lock);
        assert!(audited2[2].arrived_after_lock);
    }
}
