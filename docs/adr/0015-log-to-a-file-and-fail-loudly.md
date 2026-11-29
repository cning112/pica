---
status: accepted
---

# Problems are written to a log file, and a failed start says so

Started without a terminal, Pica's messages and panics went nowhere, and a failure to create the window or GPU device exited as if it had succeeded. Pica now appends its log to a file in the platform's log folder (`~/Library/Logs/Pica` on macOS, `%LOCALAPPDATA%\Pica\logs` on Windows, `$XDG_STATE_HOME/pica` elsewhere) as well as to standard error, records every panic with a backtrace, and keeps one previous file once the log passes 5 MB. A failed start shows a system message naming the log file and exits with a failure status. Nothing is sent anywhere; the log holds file paths and stays on the machine.

## Considered options

- **Crash reporting to a service.** Finds problems nobody mentions, but sends data off the machine and needs somewhere to receive it.
- **Rely on the operating system's crash reports.** A Rust panic that is caught or exits cleanly leaves none.

## Consequences

- If the log file cannot be created, Pica runs and logs only to standard error.
- Release builds keep unwinding panics, which the decoder containment already requires.
