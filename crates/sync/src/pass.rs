//! Lifecycle of one scheduled sync, including dry runs and failed preflights.
use crate::{
    health,
    run::{ClassifierObservation, Config, Report},
    run_sync,
};
use stagecoach_types::*;

const MISSING_CLASSIFIER: &str = "no classifier configured";
pub struct UnconfiguredJudge;
impl Judge for UnconfiguredJudge {
    fn judge(&self, _: &Message, _: &[Correction]) -> Result<VerdictBody, JudgeError> {
        Err(JudgeError::Configuration(MISSING_CLASSIFIER.into()))
    }
    fn model(&self) -> String {
        "unconfigured".into()
    }
    fn policy_hash(&self) -> String {
        "unconfigured".into()
    }
}

pub struct Pass<'a> {
    pub mail: &'a dyn MailBackend,
    pub store: &'a dyn Store,
    pub scorer: &'a dyn Scorer,
    pub notify: &'a dyn Notify,
    /// Classifier transitions already have their own persisted cadence.
    pub health_notify: &'a dyn Notify,
    pub folders: &'a [String],
}

impl Pass<'_> {
    pub fn execute(
        &self,
        cfg: &Config,
        classifier: Result<Option<Box<dyn Judge + Send + Sync>>, String>,
        dry: bool,
        matters: impl FnOnce(&mut Report) -> Result<(), String>,
    ) -> Report {
        let mut report = match classifier {
            Ok(judge) => {
                let mut report = run_sync(
                    crate::Services {
                        mail: self.mail,
                        store: self.store,
                        judge: judge.as_deref().unwrap_or(&UnconfiguredJudge),
                        scorer: self.scorer,
                        notify: self.notify,
                    },
                    cfg,
                    dry,
                    self.folders,
                );
                if report.matter_set.is_some() || report.event_set.is_some() {
                    if let Err(error) = matters(&mut report) {
                        if !dry {
                            self.notify.notify("Matter sync failed", &error);
                        }
                        report.errors.push(error);
                    }
                }
                if judge.is_none() && report.service_failure.is_none() {
                    report.classifier = ClassifierObservation::ConfigurationError;
                    report.service_failure = Some(MISSING_CLASSIFIER.into());
                    report
                        .alerts
                        .push(("Sync service failure".into(), MISSING_CLASSIFIER.into()));
                }
                report
            }
            Err(error) => {
                if !dry {
                    self.notify.notify("Sync service failure", &error);
                }
                Report {
                    classifier: ClassifierObservation::ConfigurationError,
                    service_failure: Some(error.clone()),
                    failures: 1,
                    alerts: vec![("Sync service failure".into(), error)],
                    ..Report::default()
                }
            }
        };
        if !dry {
            if let Err(error) = health::record_run(self.store, &mut report, self.health_notify) {
                self.notify.notify("Sync summary not saved", &error);
                report.errors.push(error);
            }
        }
        report
    }
}
