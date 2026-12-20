# Public testnet operator entry checklist (pre-launch prep)

Purpose: ensure each operator can enter a **future** public-testnet window with consistent, auditable readiness.

This checklist is preparation-only and does **not** authorize launch by itself.

## 1) Operator identity and ownership
- [ ] Primary operator handle, backup handle, and UTC on-call window documented.
- [ ] Incident escalation path validated against `docs/runbooks/INDEX.md`.
- [ ] Operator confirms ability to publish UTC-stamped incident updates.

## 2) Runtime access and observability
- [ ] Access to `/status`, `/runtime/status`, and `/sync/status` verified.
- [ ] Access to node logs and event stream captures verified.
- [ ] Alert channel subscription verified for runtime/sync/mining health alarms.
- [ ] Ability to export evidence artifacts into `artifacts/release-evidence/<run_id>/` verified.

## 3) Node and miner operating boundaries
- [ ] Operator acknowledges consensus parameters are frozen for readiness drills.
- [ ] Operator confirms miner remains external and standalone per `docs/MINER_FINAL.md`.
- [ ] Operator confirms no pool logic, share accounting, or payout workflow is in scope.
- [ ] Operator confirms only documented env/config surfaces will be used.

## 4) Post-GO drill execution ability (T1)

For T0 preparation the operator must know the procedures and have local/CI evidence as required by the launch runbook. Do not execute live monetary drills before authorization.
- [ ] Operator can execute restart/churn/rejoin drills from `docs/runbooks/FINAL_POW_PUBLIC_TESTNET_DRY_RUN.md`.
- [ ] Operator can execute snapshot restore/rebuild drills using `docs/runbooks/RECOVERY_ORCHESTRATION.md`.
- [ ] Operator can record drill start/end, owner, and outcomes with UTC timestamps.
- [ ] Operator can produce explicit pass/fail notes and unresolved-risk statements.

## 5) Evidence and go/no-go hygiene
- [ ] Operator can populate `dry-run/go-no-go.md` with objective criterion outcomes.
- [ ] Operator can maintain `dry-run/incident-log.md` with mitigations and residual risk.
- [ ] Operator can map collected evidence to `docs/RELEASE_EVIDENCE.md` required paths.
- [ ] Operator understands this checklist is an entry prerequisite, not a launch signal.


## 6) Post-GO public-testnet drill evidence (T1 operator attestation)

These retained 24-hour / five-node / four-miner thresholds belong to T1; they are not a mandatory private live network or pre-testnet entry evidence.
- [ ] Operator can provide UTC-bounded proof of at least 24 contiguous hours at 5 nodes + 4 external miners.
- [ ] Operator can produce at least 4 perturbation events with reconvergence timing notes and pass/fail outcomes.
- [ ] Operator can produce per-drill 0/1/2 scores with rationale, waiver owner (if conditional), and re-test links.
- [ ] Operator can document hard-stop NO-GO triggers without ambiguity in `dry-run/go-no-go.md`.
