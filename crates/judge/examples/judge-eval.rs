use stagecoach_judge::{eval, LlmJudge};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 3 {
        return Err("usage: judge-eval CONFIG.json CASES.jsonl PREDICTIONS.jsonl".into());
    }
    let judge = LlmJudge::from_config_file(&args[0])?;
    let summary = eval::run(&judge, &args[1], &args[2])?;
    summary.print(std::io::stdout())?;
    if !summary.failures.is_empty() {
        std::process::exit(1);
    }
    Ok(())
}
