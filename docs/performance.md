# Linux performance measurements

Run `scripts/benchmark-linux.sh` on a Linux desktop or CI machine with Xvfb, xdotool, Git, ripgrep, and OpenGL access. The script builds the stripped release and local mock agent, opens the actual application on an isolated X11 display, and records process metrics from `/proc`. It runs the default 20-second idle sample for both an empty application and a small workspace. Set `OXIDE_BENCH_SKIP_BUILD=1` to reuse freshly built release binaries.

Startup is measured from process launch to a visible X11 window. It measures three warm launches after an initial warmup. The small workspace contains 120 tracked source files. The large fixture contains 12,000 files in 40 directories. Terminal stress uses real desktop keyboard input to generate 20,000 lines in a PTY. Agent stress uses the deterministic fixture for five streamed turns of 2,400 chunks each. The script records separate IDE and descendant memory for each sample.

Linux PSS apportions shared pages, while summed descendant RSS counts shared pages once per process. The X server is a separate process outside the IDE process tree. Driver and desktop differences can substantially affect memory and startup. Idle CPU is computed from IDE user and system ticks divided by wall time and reported as percent of one logical CPU.

The original goals are empty IDE PSS at most 75 MB, typical project PSS at most 100 MB, idle CPU at most 0.5%, roughly one second warm startup, and a stripped executable around 30 MB or less.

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
