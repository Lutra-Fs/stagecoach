use stagecoach_sync::run::Report;
use stagecoach_types::*;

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
    let calendar = stagecoach_caldav::CalDavClient::new(c.backend()).map_err(|e| e.to_string())?;
    sync_calendar(cfg, store, mail, dry, report, &calendar)
}

fn sync_calendar(
    cfg: &crate::config::Config,
    store: &dyn Store,
    mail: &dyn MailBackend,
    dry: bool,
    report: &mut Report,
    calendar: &dyn calendar::CalendarBackend,
) -> Result<(), String> {
    let c = cfg
        .calendar
        .as_ref()
        .ok_or("configure the matter calendars")?;
    let owners = cfg
        .classifier
        .as_ref()
        .map(|c| c.owner_addresses.as_slice())
        .unwrap_or_default();
    stagecoach_sync::matters::apply(
        calendar,
        store,
        mail,
        stagecoach_sync::matters::Config {
            lists: if cfg.matters.enabled {
                Some(stagecoach_matters::live::ListScope {
                    action: c
                        .todo_list
                        .as_deref()
                        .ok_or("configure calendar.todo_list")?,
                    waiting: c
                        .waiting_list
                        .as_deref()
                        .ok_or("configure calendar.waiting_list")?,
                    groups: &cfg.matters.groups,
                })
            } else {
                None
            },
            event_calendar: c.event_calendar.as_deref(),
            zone: &c.timezone,
            owners,
            mem: &cfg.mem,
        },
        dry,
        report,
    )
}

/// Construct the configured adapters once, and defer calendar setup until the mail pass succeeds.
pub fn configured_sync(cfg: &crate::config::Config, store: &dyn Store, dry: bool) -> Report {
    configured_sync_with_rejudge(cfg, store, dry, false)
}

pub fn configured_sync_with_rejudge(
    cfg: &crate::config::Config,
    store: &dyn Store,
    dry: bool,
    rejudge: bool,
) -> Report {
    reconcile(cfg, store, dry, rejudge, None)
}

pub(crate) fn reconcile(
    cfg: &crate::config::Config,
    store: &dyn Store,
    dry: bool,
    rejudge: bool,
    shared: Option<&stagecoach_caldav::CalDavClient>,
) -> Report {
    let mail = stagecoach_mail::MailClient::new(cfg.backend());
    let mut cadence = cfg.notify.clone();
    cadence.window_seconds = 0;
    cadence.state_file.as_mut_os_string().push(".classifier");
    let scorer = cfg.scorer();
    let pass = stagecoach_sync::pass::Pass {
        mail: &mail,
        store,
        scorer: scorer.as_ref(),
        notify: &stagecoach_notify::Notifier::new(cfg.notify.clone()),
        health_notify: &stagecoach_notify::Notifier::new(cadence),
        folders: &cfg.folders,
    };
    let mut sync_cfg = cfg.sync();
    sync_cfg.rejudge = rejudge;
    pass.execute(&sync_cfg, cfg.judge(), dry, |report| match shared {
        Some(cal) => sync_calendar(cfg, store, &mail, dry, report, cal),
        None => sync_matters(cfg, store, &mail, dry, report),
    })
}
