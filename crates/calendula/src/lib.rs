//! Synchronous Calendula 0.2 master adapter with conditional writes.
mod mutation;
mod parse;
mod runner;
pub mod source;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod time;
pub mod todo;
pub use mutation::{allow_delete, revision as validate_revision, single_with as writable_event};
pub use runner::{CommandOutput, CommandRunner, ProcessRunner, SessionRunner};
use serde::Deserialize;
use stagecoach_types::calendar::*;
use std::{collections::HashSet, path::PathBuf, time::Duration};

/// Unfold RFC 5545 content lines (continuations begin with a space or tab) into one line
/// per logical content line. Used to inspect what a source *says* — component kinds,
/// property names — without changing how its bytes are stored or rewritten.
fn unfold(raw: &str) -> String {
    let mut logical = String::with_capacity(raw.len());
    let mut first = true;
    for line in raw.lines() {
        let continuation = line.starts_with([' ', '\t']);
        if continuation {
            logical.push_str(&line[1..]);
        } else {
            if !first {
                logical.push('\n');
            }
            logical.push_str(line);
        }
        first = false;
    }
    logical
}

#[derive(Debug, Clone)]
pub struct Config {
    pub binary: PathBuf,
    pub account: Option<String>,
    /// Explicit fallback for the CLI's missing calendar timezone metadata.
    pub timezone: String,
    pub timeout: Duration,
}
impl Config {
    pub fn validate(&self) -> Result<(), CalendarError> {
        time::timezone(&self.timezone)?;
        if self.binary.as_os_str().is_empty()
            || self.timeout.is_zero()
            || self.account.as_ref().is_some_and(|a| a.trim().is_empty())
        {
            return Err(time::invalid(
                "configure calendar binary, optional nonempty account and positive timeout",
            ));
        }
        Ok(())
    }
}
const READER_POOL_SIZE: usize = 4;

/// Optional conditional transport. None delegates an unmapped object to Calendula.
pub trait TodoPut: Send + Sync {
    fn put(&self, event: &Event, expected: &str, raw: &str) -> Option<Result<(), CalendarError>>;
}
pub struct Calendula<R = SessionRunner> {
    todo_put: Option<Box<dyn TodoPut>>,
    config: Config,
    runner: R,
    readers: Vec<SessionRunner>,
}
impl Calendula<SessionRunner> {
    pub fn with_todo_put(mut self, put: impl TodoPut + 'static) -> Self {
        self.todo_put = Some(Box::new(put));
        self
    }
    pub fn new(config: Config) -> Result<Self, CalendarError> {
        let runner = SessionRunner::default();
        let readers = std::iter::once(runner.clone())
            .chain((1..READER_POOL_SIZE).map(|_| SessionRunner::default()))
            .collect();
        let mut calendula = Self::with_runner(config, runner)?;
        calendula.readers = readers;
        Ok(calendula)
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawItem {
    id: String,
    #[serde(default)]
    etag: Option<String>,
    #[serde(default)]
    contents: Option<serde_json::Value>,
}
impl RawItem {
    fn raw(&self) -> Option<String> {
        let bytes = self
            .contents
            .as_ref()?
            .as_array()?
            .iter()
            .map(|v| u8::try_from(v.as_u64()?).ok())
            .collect::<Option<Vec<_>>>()?;
        String::from_utf8(bytes).ok()
    }
}
impl<R: CommandRunner> Calendula<R> {
    fn raw_items(&self, calendar: &str) -> Result<Vec<RawItem>, CalendarError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Output {
            items: Vec<RawItem>,
            next_page: Option<String>,
        }
        let output: Output = self.command(vec![
            "item".into(),
            "list".into(),
            format!("--calendar={calendar}"),
            // Zero pages size lists every item: unlike `event list` with a date range (whose
            // window must return every match), `item list` caps pages by default.
            "--page-size=0".into(),
        ])?;
        if output.next_page.is_some() {
            return Err(time::invalid(
                "incomplete calendar census; the calendar holds more items than one page lists",
            ));
        }
        Ok(output.items)
    }
    pub fn with_runner(config: Config, runner: R) -> Result<Self, CalendarError> {
        config.validate()?;
        Ok(Self {
            config,
            runner,
            readers: Vec::new(),
            todo_put: None,
        })
    }
    fn read_batch<T: Send>(
        &self,
        calendars: &[&str],
        single: impl Fn(&Self, &str) -> Result<T, CalendarError>,
        pooled: impl Fn(&Calendula<SessionRunner>, &str) -> Result<T, CalendarError> + Sync,
    ) -> Vec<Result<T, CalendarError>> {
        let readers = &self.readers;
        if calendars.len() < 2 || readers.is_empty() {
            return calendars
                .iter()
                .map(|calendar| single(self, calendar))
                .collect();
        }
        let chunk_size = calendars.len().div_ceil(readers.len());
        std::thread::scope(|scope| {
            let mut workers = Vec::new();
            for (runner, chunk) in readers.iter().zip(calendars.chunks(chunk_size)) {
                let reader = Calendula {
                    config: self.config.clone(),
                    runner: runner.clone(),
                    readers: Vec::new(),
                    todo_put: None,
                };
                let pooled = &pooled;
                workers.push(scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|calendar| pooled(&reader, calendar))
                        .collect::<Vec<_>>()
                }));
            }
            workers
                .into_iter()
                .flat_map(|worker| worker.join().expect("calendar worker panicked"))
                .collect()
        })
    }
    fn command<T: serde::de::DeserializeOwned>(
        &self,
        tail: Vec<String>,
    ) -> Result<T, CalendarError> {
        // The range completeness guarantee is verified only for CalDAV REPORTs.
        let mut args = vec![
            "--json".into(),
            "--log-level=off".into(),
            "--backend=caldav".into(),
        ];
        if let Some(account) = &self.config.account {
            args.push(format!("--account={account}"));
        }
        args.extend(tail);
        let output = self
            .runner
            .run(&self.config.binary, &args, self.config.timeout)
            .map_err(|_| {
                CalendarError::Service(
                    "cannot run calendula; check installation, credentials and timeout".into(),
                )
            })?;
        if !output.success {
            return Err(mutation::failure(&output.stdout));
        }
        serde_json::from_slice(&output.stdout)
            .map_err(|_| time::invalid("unexpected calendula JSON; verify CLI version and schema"))
    }
}
fn nonempty(value: &str) -> Result<(), CalendarError> {
    if value.trim().is_empty() {
        Err(time::invalid("provide a nonempty calendar or event id"))
    } else {
        Ok(())
    }
}
impl<R: CommandRunner> CalendarBackend for Calendula<R> {
    fn calendars(&self) -> Result<Vec<Calendar>, CalendarError> {
        #[derive(Deserialize)]
        struct Row {
            id: String,
            // `displayName` from the CalDAV listing; the unified listing says `name`.
            #[serde(alias = "displayName")]
            name: String,
            /// Accepted component kinds; absent when the listing does not say.
            #[serde(default)]
            components: Option<Vec<String>>,
        }
        #[derive(Deserialize)]
        struct Output {
            calendars: Vec<Row>,
        }
        // The protocol-specific listing is preferred: it also reports each calendar's
        // accepted component kinds (RFC 4791 5.2.3), which the unified `calendar list`
        // does not carry. When it is unavailable (a backend without the extra verb),
        // the unified listing still answers, with components unknown — nothing is
        // filtered then, so reads never silently lose a calendar.
        let caldav: Result<Output, CalendarError> =
            self.command(vec!["caldav".into(), "list".into()]);
        let output = match caldav {
            Ok(output) => output,
            Err(_) => self.command(vec!["calendar".into(), "list".into()])?,
        };
        let mut ids = HashSet::new();
        if output.calendars.len() > 100 {
            return Err(time::invalid(
                "too many calendars; narrow the configured account",
            ));
        }
        output
            .calendars
            .into_iter()
            .map(|row| {
                nonempty(&row.id)?;
                if !ids.insert(row.id.clone()) {
                    return Err(time::invalid(
                        "duplicate calendar identities in CLI response",
                    ));
                }
                Ok(Calendar {
                    id: row.id,
                    name: row.name,
                    timezone: Some(self.config.timezone.clone()),
                    components: row.components,
                })
            })
            .collect()
    }
    fn has_event_uid(&self, calendar: &str, uid: &str) -> Result<bool, CalendarError> {
        use ical::parser::Component as _;

        for item in self.raw_items(calendar)? {
            let raw = item
                .raw()
                .ok_or_else(|| time::invalid("unreadable calendar item"))?;
            if todo::calendar_object(&raw)?.events.iter().any(|event| {
                event
                    .get_property("UID")
                    .and_then(|p| p.value.as_deref())
                    .is_some_and(|value| source::unescape(value) == uid)
            }) {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn event_uids(&self, calendar: &str) -> Result<HashSet<String>, CalendarError> {
        use ical::parser::Component as _;

        let mut uids = HashSet::new();
        for item in self.raw_items(calendar)? {
            let raw = item
                .raw()
                .ok_or_else(|| time::invalid("unreadable calendar item"))?;
            for event in todo::calendar_object(&raw)?.events {
                if let Some(value) = event.get_property("UID").and_then(|p| p.value.as_deref()) {
                    uids.insert(source::unescape(value));
                }
            }
        }
        Ok(uids)
    }
    fn events(&self, calendar: &str, from: &str, to: &str) -> Result<Vec<Event>, CalendarError> {
        nonempty(calendar)?;
        let (from_time, to_time) = time::range(from, to)?;
        // Expand inclusive CLI dates to encompass all offsets, then filter by absolute overlap.
        let first = from_time
            .with_timezone(&chrono::Utc)
            .date_naive()
            .pred_opt()
            .ok_or_else(|| time::invalid("date range is out of bounds"))?;
        let last = to_time
            .with_timezone(&chrono::Utc)
            .date_naive()
            .succ_opt()
            .ok_or_else(|| time::invalid("date range is out of bounds"))?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Output {
            events: Vec<parse::Row>,
            next_page: Option<String>,
        }
        let output: Output = self.command(vec![
            "event".into(),
            "list".into(),
            format!("--calendar={calendar}"),
            format!("--from={first}"),
            format!("--to={last}"),
        ])?;
        if output.next_page.is_some() {
            return Err(time::invalid(
                "incomplete event listing; narrow the requested range",
            ));
        }
        if output.events.len() > 1000 {
            return Err(time::invalid("too many events; narrow the requested range"));
        }
        let mut ids = HashSet::new();
        let mut events = Vec::new();
        for row in output.events {
            if !ids.insert((row.id.clone(), row.uid.clone(), row.recurrence_id.clone())) {
                return Err(time::invalid(
                    "duplicate or recurring event identities require occurrence expansion",
                ));
            }
            let event = row.event(calendar, &self.config.timezone, None)?;
            let (start, end) = time::event_bounds(&event, Some(&self.config.timezone))?;
            if start < to_time && end > from_time {
                events.push(event);
            }
        }
        events.sort_by_key(|e| {
            time::event_bounds(e, Some(&self.config.timezone))
                .unwrap()
                .0
        });
        Ok(events)
    }
    fn events_batch(
        &self,
        calendars: &[&str],
        from: &str,
        to: &str,
    ) -> Vec<Result<Vec<Event>, CalendarError>> {
        self.read_batch(
            calendars,
            |backend, calendar| backend.events(calendar, from, to),
            |reader, calendar| reader.events(calendar, from, to),
        )
    }
    fn get(&self, calendar: &str, id: &str) -> Result<Event, CalendarError> {
        let object = self.get_object(calendar, id)?;
        if object.events.len() != 1 {
            return Err(time::invalid(
                "multiple components; use calendar.object to read the full series",
            ));
        }
        Ok(object.events.into_iter().next().unwrap())
    }
    fn get_object(&self, calendar: &str, id: &str) -> Result<CalendarObject, CalendarError> {
        nonempty(calendar)?;
        nonempty(id)?;
        #[derive(Deserialize)]
        struct Output {
            contents: String,
            events: Vec<parse::Row>,
        }
        let output: Output = self.command(vec![
            "event".into(),
            "read".into(),
            format!("--calendar={calendar}"),
            "--".into(),
            id.into(),
        ])?;
        if output.events.is_empty() {
            // A VTODO: the component-agnostic item API reads any component by id. `event
            // read` is VEVENT-only by design, so an empty events list means the object
            // holds another component kind (or none at all).
            #[derive(Deserialize)]
            struct Item {
                #[serde(default)]
                contents: String,
                #[serde(default)]
                etag: Option<String>,
            }
            let item: Item = self.command(vec![
                "item".into(),
                "read".into(),
                format!("--calendar={calendar}"),
                "--".into(),
                id.into(),
            ])?;
            let mut parsed = todo::todo(
                &item.contents,
                calendar,
                id,
                Some(self.config.timezone.as_str()),
            )?;
            // `item read` reports the ETag beside the contents; the parsed item carries it
            // so conditional writes and read-backs work exactly as events do.
            parsed.revision = item.etag.clone();
            // A series (master plus RECURRENCE-ID overrides) is carried whole: the shared
            // `CalendarObject` contract represents every component, and reads stay
            // available while writes are gated by the one-component rule.
            let mut overrides = todo::overrides(
                &item.contents,
                calendar,
                Some(self.config.timezone.as_str()),
            )?;
            for event in &mut overrides {
                event.revision = item.etag.clone();
            }
            let revision = item.etag.clone();
            let mut events = vec![parsed];
            events.append(&mut overrides);
            return Ok(CalendarObject {
                id: id.into(),
                calendar: calendar.into(),
                revision,
                events,
                source: Some(item.contents),
            });
        }
        let events = output
            .events
            .into_iter()
            .map(|row| {
                if row.id != id {
                    return Err(time::invalid(
                        "calendar returned a different server object id",
                    ));
                }
                row.event(
                    calendar,
                    &self.config.timezone,
                    Some(output.contents.clone()),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let revision = events[0].revision.clone();
        if events.iter().any(|e| e.revision != revision) {
            return Err(time::invalid("inconsistent object revisions"));
        }
        Ok(CalendarObject {
            id: id.into(),
            calendar: calendar.into(),
            revision,
            events,
            source: Some(output.contents),
        })
    }
    fn todos(&self, calendar: &str) -> Result<Census, CalendarError> {
        nonempty(calendar)?;
        // The raw item census: every component kind, no server-side date filter (the
        // CalDAV comp-filter couples a time-range to the component kind, and RFC 4791
        // defines the overlap test against a component's own start and end, which a
        // to-do without them would fail for the wrong reason). Complete or cancelled
        // to-dos are included: the caller filters by status.
        let items = self.raw_items(calendar)?;
        // No cap on the census itself: a calendar of many old events and few to-dos is
        // ordinary, and refusing it would fail every agenda. The subprocess stream cap
        // (16 MiB) remains the hard bound on one response; a census that exceeds it fails
        // loudly instead of truncating.
        let mut todos = Vec::new();
        let mut unreadable = Vec::new();
        for item in items {
            let raw = item.raw();
            let Some(raw) = raw else {
                unreadable.push(item.id);
                continue;
            };
            if todo::known_non_todo(&raw) {
                continue;
            }
            // One unreadable to-do never fails the census or the agenda: it is counted
            // by id, so nothing disappears silently, and the rest of the list reads on.
            match todo::todo(
                &raw,
                calendar,
                &item.id,
                Some(self.config.timezone.as_str()),
            ) {
                Ok(mut parsed) => {
                    parsed.revision = item.etag;
                    todos.push(parsed);
                }
                Err(_) => unreadable.push(item.id),
            }
        }
        todos.sort_by(|a, b| a.uid.cmp(&b.uid));
        Ok(Census { todos, unreadable })
    }
    fn todos_batch(&self, calendars: &[&str]) -> Vec<Result<Census, CalendarError>> {
        self.read_batch(
            calendars,
            |backend, calendar| backend.todos(calendar),
            |reader, calendar| reader.todos(calendar),
        )
    }
    fn create(&self, event: &Event, confirmed: bool) -> Result<CalendarMutation, CalendarError> {
        self.mutate_with(event, None, false, confirmed)
    }
    fn update(
        &self,
        event: &Event,
        revision: &str,
        confirmed: bool,
    ) -> Result<CalendarMutation, CalendarError> {
        self.mutate_with(event, Some(revision), false, confirmed)
    }
    fn delete(
        &self,
        calendar: &str,
        id: &str,
        revision: &str,
        confirmed: bool,
    ) -> Result<CalendarMutation, CalendarError> {
        let event = self.checked_current_with(calendar, id, revision, confirmed)?;
        self.mutate_with(&event, Some(revision), true, confirmed)
    }
    fn free_busy(&self, from: &str, to: &str) -> Result<Vec<BusyInterval>, CalendarError> {
        time::range(from, to)?;
        let calendars: Vec<_> = self
            .calendars()?
            .into_iter()
            .filter(|calendar| calendar.accepts(Component::Event))
            .collect();
        let ids: Vec<_> = calendars.iter().map(|c| c.id.as_str()).collect();
        let mut busy = Vec::new();
        for (calendar, rows) in calendars.iter().zip(self.events_batch(&ids, from, to)) {
            busy.extend(time::busy_events(
                &rows?,
                calendar.timezone.as_deref(),
                from,
                to,
            )?);
        }
        time::merge_busy(&busy, from, to)
    }
}
