# Linux performance measurements

Run `scripts/benchmark-linux.sh` on a Linux desktop or CI machine with Xvfb, xdotool, Git, ripgrep, and OpenGL access. The script builds the stripped release and local mock agent, opens the actual application on an isolated X11 display, and records process metrics from `/proc`. It runs the default 20-second idle sample for both an empty application and a small workspace. Set `OXIDE_BENCH_SKIP_BUILD=1` to reuse freshly built release binaries.

Startup is measured from process launch to a visible X11 window. It measures three warm launches after an initial warmup. The small workspace contains 120 tracked source files. The large fixture contains 12,000 files in 40 directories. Terminal stress uses real desktop keyboard input to generate 20,000 lines in a PTY. Agent stress uses the deterministic fixture for five streamed turns of 2,400 chunks each. The script records separate IDE and descendant memory for each sample.

Linux PSS apportions shared pages, while summed descendant RSS counts shared pages once per process. The X server is a separate process outside the IDE process tree. Driver and desktop differences can substantially affect memory and startup. Idle CPU is computed from IDE user and system ticks divided by wall time and reported as percent of one logical CPU.

The original goals are empty IDE PSS at most 75 MB, typical project PSS at most 100 MB, idle CPU at most 0.5%, roughly one second warm startup, and a stripped executable around 30 MB or less.

## Unsaved-buffer recovery

Measured December 20, 2026 against `41a2abe` on the i9-13900KF, with the same Xvfb window and two llvmpipe threads for both release builds. Each row uses the median of three trials that alternated builds. Each trial opened the same Rust fixture, typed 24 characters over roughly 1.2 seconds, and waited for background work. The original file stayed untouched.

| Metric | 96 KiB before → after | 10 MiB before → after |
| --- | ---: | ---: |
| Window startup | 41.4 → 40.9 ms | 40.9 → 41.1 ms |
| First editor paint | 59.0 → 52.8 ms | 46.5 → 53.7 ms |
| First key to paint | 31.3 → 25.4 ms | 12.6 → 6.9 ms |
| Pre-open IDE PSS | 70.1 → 70.7 MiB | 70.1 → 70.6 MiB |
| Dirty-buffer IDE PSS | 88.4 → 86.1 MiB | 86.5 → 86.9 MiB |
| CPU during edit and checkpoint sample | 1,680 → 1,610 ms | 810 → 830 ms |

Input and paint were sampled at roughly 6 ms intervals, and memory measurements varied between runs. Each 1.8-second idle sample recorded at most 20 ms of process CPU in either build. The 10 MiB recovery copy comprised one 10 MiB base file and a 32-byte checkpoint for the 24-character edit, plus small metadata files. Subsequent checkpoints replace the delta. The release binary grew from 29,919,152 to 30,007,280 bytes (+0.29%).

## Editable large files

Measured December 20, 2026 against `264f216` on the same i9-13900KF and Linux 7.0.0-48, using Xvfb with two llvmpipe threads. Each entry is the median of three release-build runs with fresh app state and no agent process. The fixtures were the same 99,372-byte copy of `src/app.rs`, 1 MiB and 10 MiB of repeated Rust statements, and a 512 KiB Rust string on one line.

| File | First editor paint before → after | Peak IDE PSS before → after | Typing response before → after | Open CPU before → after |
| --- | ---: | ---: | ---: | ---: |
| `app.rs` | 44.1 → 13.3 ms | 95.7 → 79.1 MiB | 6.3 → 6.5 ms | 80 → 90 ms |
| 1 MiB Rust | 12.8 → 12.8 ms | 76.2 → 79.4 MiB | read-only → 12.5 ms | 40 → 80 ms |
| 10 MiB Rust | unavailable → 38.2 ms | unavailable → 93.4 MiB | unavailable → 6.5 ms | unavailable → 110 ms |
| 512 KiB single line | 6.7 → 13.4 ms | 74.2 → 77.5 MiB | read-only → 6.6 ms | 30 → 80 ms |

Open time measures the first visible change in the editor area after clicking the file. Open CPU includes the following 240 ms, when background highlighting can run. Typing response measures a keypress to a changed editor image, with roughly 6 ms polling resolution, and a save confirms the edit. Peak PSS covers opening, scrolling, typing, and saving. A fixed burst of 35 scroll events used 1.24–1.26 CPU seconds before and 1.25–1.27 CPU seconds after, including software rendering. Pre-open PSS stayed around 73 MiB. The release binary grew from 29,791,120 to 29,919,152 bytes (+0.43%).

## Optional agent downloads

Measured December 6, 2026 with the same locked release build and benchmark before and after adding the manager. Both runs used the same i9-13900KF, Ubuntu 26.04.1 LTS, Linux 7.0.0-44, and Xvfb with llvmpipe on LLVM 22.1.2. The baseline was `bd1e7ff`. Each run started with fresh application state.

| Metric | Before | After | Change |
| --- | ---: | ---: | ---: |
| Stripped executable | 27,500,976 B | 27,847,696 B | +346,720 B (+1.26%) |
| Gzipped executable (`gzip -cn`) | 7,206,253 B | 7,355,081 B | +148,828 B |
| Median warm window startup | 59 ms | 57 ms | −2 ms |
| Empty IDE PSS | 73,938 KiB | 74,178 KiB | +240 KiB |
| Empty IDE RSS | 118,532 KiB | 119,920 KiB | +1,388 KiB |
| Typical workspace PSS | 75,360 KiB | 75,797 KiB | +437 KiB |
| Typical workspace RSS | 120,148 KiB | 121,696 KiB | +1,548 KiB |
| Idle CPU, empty and typical workspace | 0.000% | 0.000% | 0.000 pp |
| Idle descendant processes, empty and typical workspace | 0 | 0 | 0 |
| Large workspace PSS | 75,635 KiB | 75,785 KiB | +150 KiB |
| PTY after 20,000 lines, IDE PSS | 83,715 KiB | 83,983 KiB | +268 KiB |
| After five mock turns, IDE PSS | 83,103 KiB | 83,262 KiB | +159 KiB |

Warm samples were 59, 59, and 58 ms before and 57, 57, and 57 ms after. The 2 ms difference is smaller than the window polling interval. Each idle sample ran for 20 seconds and recorded zero process ticks. Empty PSS was 75.71 MB before and 75.96 MB after in decimal units, slightly above the 75 MB target in both runs. The small memory changes reflect single snapshots and can vary with graphics and system-library sharing.

Both runs completed the editor, terminal, large-workspace, mock streaming, profile switching, and replay scenarios. A separate fresh GUI launch with Codex and OpenCode already installed had zero descendants and 74,927 KiB PSS in a small disposable workspace. The release added no Rust dependencies and contains no agent binaries or Node runtime. The [agent compatibility matrix](agent-compatibility.md) lists provider download and installed sizes separately.

## Reference results

Measured December 5, 2026 on an Intel Core i9-13900KF running Ubuntu 26.04.1 LTS, Linux 7.0.0-44-generic, and Xvfb with llvmpipe on LLVM 22.1.2. The executable was stripped and measured **27,500,976 bytes**. The median warm window startup was **58 ms** across three launches of 60, 58, and 58 ms. The 20-second empty and typical-workspace samples each recorded **0.000% IDE CPU** at the resolution of Linux process ticks.

| Scenario | IDE PSS (KiB) | IDE RSS (KiB) | Descendant PSS (KiB) | Descendant RSS (KiB) | Descendants |
| --- | ---: | ---: | ---: | ---: | ---: |
| Empty IDE | 72,467 | 119,784 | 0 | 0 | 0 |
| Typical workspace, 120 files | 73,896 | 121,348 | 0 | 0 | 0 |
| After 12 file open and close cycles | 59,911 | 124,800 | 0 | 0 | 0 |
| PTY after 20,000 output lines | 64,848 | 129,924 | 6,027 | 9,724 | 1 |
| After four additional PTY tabs exited | 64,936 | 130,012 | 6,027 | 9,724 | 1 |
| Large workspace, 12,000 files | 73,990 | 121,356 | 0 | 0 | 0 |
| After Quick Open in the large workspace | 75,738 | 123,104 | 0 | 0 | 0 |
| During project search in the large workspace | 76,320 | 123,688 | 0 | 0 | 1 |
| After the first mock stream | 79,358 | 126,744 | 716 | 2,784 | 1 |
| After five mock streams | 81,418 | 128,804 | 720 | 2,788 | 1 |
| After switching between two connected mock profiles | 82,804 | 130,320 | 923 | 5,448 | 2 |
| After native mock history restoration on relaunch | 75,603 | 123,076 | 690 | 2,560 | 1 |

Empty and typical-workspace PSS were about 74.2 MB and 75.7 MB in decimal units. Each workload row records a single snapshot. PSS can shift with other processes sharing the same graphics and system-library pages. The large-search sample caught one subprocess during a launch or exit transition. Mock-agent subprocess measurements describe the fixture. Measure a provider separately to estimate its process cost.

The native UI smoke tests opened and saved a Rust file, replayed cached agent history, and exercised a mock tool approval, form answer, workspace edit, and client terminal approval. PTY checks used Bash with `xterm-256color`, Vim 9.1 for an interactive edit and save, htop 3.4.1 for an alternate-screen session, Git status, and the Maven 3.9.12 and npm version commands. Bash Ctrl+C interrupted a foreground program and Ctrl+D exited with status zero.
