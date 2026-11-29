use stagecoach_sync::run::Report;
use stagecoach_types::*;

pub struct UnconfiguredJudge;
impl Judge for UnconfiguredJudge {
    fn judge(&self, _: &Message, _: &[Correction]) -> Result<VerdictBody, JudgeError> {
        Err(JudgeError::Configuration("no classifier configured".into()))
    }
    fn model(&self) -> String {
        "unconfigured".into()
    }
    fn policy_hash(&self) -> String {
        "unconfigured".into()
    }
}

pub struct DisabledScorer;
impl Scorer for DisabledScorer {
    fn score(&self, _: &Message) -> Score {
        Score::Disabled
    }
}

pub fn sync_matters(
    cfg: &crate::config::Config,
    store: &dyn Store,
    mail: &dyn MailBackend,
    dry: bool,
    report: &mut Report,
) -> Result<(), String> {
    let c = cfg
        .calendar
        .as_ref()
        .ok_or("configure the matter calendars")?;
    let calendar = stagecoach_calendula::Calendula::new(c.backend()).map_err(|e| e.to_string())?;
    let owners = cfg
        .classifier
        .as_ref()
        .map(|c| c.owner_addresses.as_slice())
        .unwrap_or_default();
    stagecoach_sync::matters::apply_groups(
        &calendar,
        store,
        mail,
        c.todo_list
            .as_deref()
            .ok_or("configure calendar.todo_list")?,
        c.waiting_list
            .as_deref()
            .ok_or("configure calendar.waiting_list")?,
        &cfg.matters.groups,
        &c.timezone,
        owners,
        &cfg.mem,
        dry,
        report,
    )
}
