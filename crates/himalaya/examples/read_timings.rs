//! Explicit real-account benchmark; never invoked by tests. Reads do not set Seen.
use stagecoach_himalaya::{CommandRunner, Config, Himalaya, ProcessRunner, SessionRunner};
use stagecoach_types::{MailBackend, INBOX};
use std::time::Instant;
fn measure(name: &str, runner: impl CommandRunner) -> Result<(), Box<dyn std::error::Error>> {
    let mail = Himalaya::with_runner(Config::default(), runner);
    let start = Instant::now();
    let census = mail.list(INBOX, usize::MAX)?;
    let listed = start.elapsed();
    let read_start = Instant::now();
    for envelope in census.iter().take(20) {
        mail.read(&envelope.at)?;
    }
    println!(
        "{name}: envelopes={} reads={} census_ms={:.1} reads_ms={:.1} total_ms={:.1}",
        census.len(),
        census.len().min(20),
        listed.as_secs_f64() * 1000.,
        read_start.elapsed().as_secs_f64() * 1000.,
        start.elapsed().as_secs_f64() * 1000.
    );
    Ok(())
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    measure("ProcessRunner", ProcessRunner)?;
    measure("SessionRunner", SessionRunner::default())
}
