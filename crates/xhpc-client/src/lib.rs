pub mod api;
mod login;
mod native;
pub mod queries;
pub mod terminal;
pub mod transfer;
pub mod tunnel;
pub use login::{Lease, Login, Pty};
#[cfg(unix)]
mod mux;
mod plan;
mod proxy;
pub use proxy::proxy_command;
mod ssh;

pub use plan::{Native, Plan};
pub use ssh::{Output, askpass};
use xhpc_slurm::jobs::parse_submission;

/// A missing acknowledgement is not a reason to send another sbatch.
pub fn submission_id(output: &Output) -> Result<String, String> {
    if output.timed_out || output.exit_code == 255 || output.stdout_truncated {
        return Err("submission_unknown: check squeue and sacct before submitting again".into());
    }
    if output.exit_code != 0 {
        return Err(format!("sbatch failed (exit {})", output.exit_code));
    }
    parse_submission(&output.stdout).map_err(|_| {
        "submission_unknown: no unambiguous job ID received, check squeue and sacct".into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_or_incomplete_submission_reply_is_ambiguous() {
        let mut reply = Output {
            stdout: "101_2;demo\n".into(),
            stderr: "warning".into(),
            exit_code: 0,
            elapsed_ms: 5,
            stdout_truncated: false,
            stderr_truncated: false,
            timed_out: false,
        };
        assert_eq!(submission_id(&reply).unwrap(), "101_2");
        reply.exit_code = 255;
        assert!(
            submission_id(&reply)
                .unwrap_err()
                .starts_with("submission_unknown")
        );
        reply.exit_code = 0;
        reply.stdout.clear();
        assert!(
            submission_id(&reply)
                .unwrap_err()
                .starts_with("submission_unknown")
        );
    }
}
