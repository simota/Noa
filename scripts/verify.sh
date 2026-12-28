#!/usr/bin/env bash
# One command for a person, an agent and CI.
#   scripts/verify.sh          the checks that reach what changed since main
#   scripts/verify.sh --full   every check, as CI runs it
#   scripts/verify.sh --full --part core|widgets|preview[,...]
#                              one or more of the three parts of --full, which
#                              CI's jobs run side by side; together they are
#                              --full
# Each check's output is in .verify/<check>.log, its time in .verify/timings.
# Exits 1 and names every check that failed.
#
# Sandboxed agents: export CARGO_NET_OFFLINE=true (dependencies are already
# fetched), and run with the sandbox disabled when noa-pty or noa-ipc tests are
# reached: they need openpty and a loopback bind.
set -uo pipefail
cd "$(dirname "$0")/.."
# .verify/manifests: what was built, for scripts/ci-trim-target.sh.
mkdir -p .verify && : >.verify/timings && : >.verify/manifests

# CI installs 1.92.0 and makes it the default. Pin the same toolchain here so a
# newer local `stable` (with newer lints) does not disagree with CI.
export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-1.92.0}"
os=$(uname -s)

failed=()
run() {                       # run <name> <command> [args...]
  local name=$1 start=$SECONDS log=".verify/$1.log"; shift
  printf '== %s\n' "$name"
  if "$@" >"$log" 2>&1; then
    printf '   ok\n'
    # Where the time went: each build, and each test binary with its count.
    sed $'s/\033\\[[0-9;]*m//g' "$log" |
      grep -E '^ +Finished .* target|^ +Running (unittests|tests/)|^test result:|^e2e: ' |
      sed -E 's/^ */     /; s| \(.*/deps/.*||'
  else
    printf '   FAILED: see %s\n' "$log"
    tail -n 40 "$log"
    # Name the cause of the failures an environment produces, not the change.
    if grep -q 'PermissionDenied' "$log"; then
      echo "   hint: noa-pty tests need openpty and noa-ipc/noa-app ctl tests bind loopback;"
      echo "         a sandbox denies both (PermissionDenied): rerun with the sandbox disabled"
    fi
    if [ "$(id -u)" = 0 ] && [ "$name" = web-preview ]; then
      echo "   hint: run as a user that is not root: Chromium does not start as root with its"
      echo "         sandbox, and root may read the files that some tests expect to be refused"
    fi
    if grep -qE 'failed to (download|get|load)|Could not resolve host|no matching package named' "$log"; then
      echo "   hint: a dependency could not be fetched; with dependencies already fetched,"
      echo "         export CARGO_NET_OFFLINE=true (a widget's own dependencies may still need the network)"
    fi
    failed+=("$name")
  fi
  printf '%s\t%ss\n' "$name" "$((SECONDS - start))" >>.verify/timings
}

# A changed path matching this, or a deleted one, reaches code no related test
# names: the gate itself, the workspace manifests and lockfile, vendored crates.
widens='^(scripts/verify\.sh|\.github/|Cargo\.(toml|lock)$|vendor/|\.cargo/|rust-toolchain)'

# Changed path -> the workspace package that owns or embeds it (include_str!).
package_of() {
  case $1 in
    crates/*/*) local d=${1#crates/}; echo "${d%%/*}" ;;
    bin/noa/*) echo noa ;;
    tests/parity/*) echo noa-parity ;;
    bench/probes/drain-staircase/*) echo drain-staircase ;;
    shell-integration/*) echo noa-pty ;;
    scripts/gen-themes) echo noa-theme ;;
    docs/AGENT_WORKFLOW.md | docs/CONFIGURATION.md | assets/Noa.sdef) echo noa-app ;;
  esac
}

# The crate layering (noa-core at the bottom, noa-app at the top), the GUI
# crates (wgpu, winit) kept out of noa-grid and below, and no vte or
# alacritty_terminal: scripts/check-boundaries.py.
boundaries() { python3 -I -B scripts/check-boundaries.py --cargo; }

# widgets/agent-dashboard, widgets/repo-browser, widgets/web-preview, widgets/discussion,
# widgets/competition, widgets/review, widgets/verify, widgets/tasks,
# widgets/scaffold, widgets/workflow, widgets/ember, widgets/agent-usage and widgets/widget-host are crates of their own, outside the
# workspace. Each is built with its tests everywhere; the tests run on macOS
# only, because some expect the text widths of macOS's system fonts. The
# exceptions are widgets/web-preview, whose tests run everywhere but for the few
# named below, and widgets/agent-usage, widgets/tasks, widgets/scaffold, widgets/workflow, widgets/ember and widgets/widget-host (no
# font-dependent test), whose tests run everywhere. Which widget ships on which
# platform is dev/scaffold/registry.json's to say, checked by the registration
# checker.
dashboard=widgets/agent-dashboard/Cargo.toml
browser=widgets/repo-browser/Cargo.toml
web_preview=widgets/web-preview/Cargo.toml
discussion=widgets/discussion/Cargo.toml
competition=widgets/competition/Cargo.toml
review=widgets/review/Cargo.toml
verify=widgets/verify/Cargo.toml
tasks=widgets/tasks/Cargo.toml
scaffold=widgets/scaffold/Cargo.toml
workflow=widgets/workflow/Cargo.toml
ember=widgets/ember/Cargo.toml
usage=widgets/agent-usage/Cargo.toml
widget_host=widgets/widget-host/Cargo.toml
widget_check() {
  echo "$1" >>.verify/manifests
  cargo build --manifest-path "$1" --locked --all-targets || return
  if [ "$os" = Darwin ]; then
    cargo test --manifest-path "$1" --locked
  elif [ "$1" = "$web_preview" ]; then
    web_preview_tests_off_macos
  fi
}
# The web preview's tests that run a program only macOS has: avconvert, which
# makes the MP4, sandbox-exec, or its /usr/bin/time -l. Every other test runs
# everywhere, a new one too.
web_preview_macos_tests=(
  drawing::a_comparison_that_was_handed_over_is_no_failure
  drawing::a_damaged_movie_is_refused_without_its_size_in_memory
  drawing::a_huge_picture_file_is_refused_without_its_size_in_memory
  drawing::a_picture_that_is_larger_than_its_movie_says_is_not_decoded
  drawing::a_video_that_was_made_smaller_is_reported_as_it_is
  drawing::an_error_names_no_file_that_is_gone
  drawing::an_mp4_lasts_as_long_as_the_recording_however_it_ends
  drawing::an_old_recording_goes_once_the_new_one_is_handed_over_and_not_before
)
web_preview_macos_scenarios=(
  "a recording goes on behind a popup"
  "a recording has a plain and an annotated video"
  "before and after stand side by side"
)
web_preview_tests_off_macos() {
  local name tests=() scenarios=()
  for name in "${web_preview_macos_tests[@]}"; do tests+=(--skip "$name"); done
  for name in "${web_preview_macos_scenarios[@]}"; do scenarios+=(--skip "$name"); done
  cargo test --manifest-path "$web_preview" --locked --lib --bins --test guard || return
  cargo test --manifest-path "$web_preview" --locked --test control_cli -- "${tests[@]}" || return
  cargo test --manifest-path "$web_preview" --locked --test e2e -- "${scenarios[@]}"
}
usage_check() {
  echo "$1" >>.verify/manifests
  cargo build --manifest-path "$1" --locked --all-targets || return
  cargo test --manifest-path "$1" --locked
}
# The packages a widget is built from by path: itself and the Noa crates it uses.
widget_uses() {
  cargo tree --manifest-path "$1" --locked -e normal --prefix none -f '{p}' |
    awk '/ \(\// {print $1}' | sort -u
}

full=0 part= changed=(); [ "${1:-}" = "--full" ] && full=1
if [ "$full" = 1 ] && [ "${2:-}" = --part ]; then
  part=${3:-}
  [[ $part =~ ^(core|widgets|preview)(,(core|widgets|preview))*$ ]] ||
    { echo "verify: --part takes core, widgets and preview, separated by commas" >&2; exit 2; }
fi
# A check of --full belongs to one part; without --part every part runs.
# Registration is the cheap exception: it runs on every invocation.
# The parts are balanced on CI's times, not by topic: that is why some widgets
# sit in core and preview.
in_part() { [ -z "$part" ] || [[ ,$part, = *",$1,"* ]]; }
[ "$full" = 0 ] && while IFS= read -r path; do
  if [ ! -e "$path" ] || [[ $path =~ $widens ]]; then echo "verify: $path widens the change"; full=1; break; fi
  changed+=("$path")
done < <({ git diff --name-only "${VERIFY_BASE:-$(git merge-base HEAD main)}" --; git ls-files --others --exclude-standard; } | sort -u)

in_part core && run format cargo fmt --all -- --check
in_part core && run boundaries boundaries
# No #[allow]/#[expect]/#[ignore] added without a stated reason.
run diff-guards python3 -I -B scripts/check-diff-guards.py
# Every widget is registered wherever dev/scaffold/registry.json says it should be.
run registration python3 -I -B scripts/check-widget-registration.py

if [ "$full" = 1 ]; then
  # CI gates clippy on Linux only: on macOS, Linux-only code is dead and
  # `-D warnings` fails on it.
  # #TODO(agent): OUT-OF-SCOPE — macOS clippy -D warnings is red on main (8 dead_code errors in noa-app linux_tabs.rs, quick_terminal.rs, text_panel.rs); gate it here once fixed.
  [ "$os" = Linux ] && in_part core && run clippy cargo clippy --workspace --all-targets --locked -- -D warnings
  in_part core && echo Cargo.toml >>.verify/manifests
  in_part core && run build cargo build --workspace --locked
  in_part core && run test cargo test --workspace --locked
  in_part core && run dashboard widget_check "$dashboard"
  in_part preview && run browser widget_check "$browser"
  in_part preview && run web-preview widget_check "$web_preview"
  in_part core && run discussion widget_check "$discussion"
  in_part widgets && run competition widget_check "$competition"
  in_part widgets && run review widget_check "$review"
  in_part widgets && run verify widget_check "$verify"
  in_part widgets && run tasks usage_check "$tasks"
  in_part widgets && run scaffold usage_check "$scaffold"
  in_part preview && run workflow usage_check "$workflow"
  in_part widgets && run ember usage_check "$ember"
  in_part core && run usage usage_check "$usage"
  in_part core && run widget-host usage_check "$widget_host"
  in_part core && run hook-test python3 -I -B scripts/test_noa_agent_hook.py
  in_part core && run skill-install-test python3 -I -B scripts/test_install_agent_skill.py
  in_part core && run skill-scripts-test python3 -B -m unittest discover -s scripts/tests -p 'test_skill_scripts.py'
  in_part core && run factory-skill-test python3 -B -m unittest discover -s scripts/tests -p 'test_noa_factory_skill.py'
  in_part core && run registration-test python3 -I -B -m unittest discover -s scripts/tests -p 'test_check_widget_registration.py'
  in_part core && run boundaries-test python3 -I -B -m unittest discover -s scripts/tests -p 'test_check_boundaries.py'
  in_part core && run diff-guards-test python3 -I -B -m unittest discover -s scripts/tests -p 'test_check_diff_guards.py'
  if [ "$os" = Linux ]; then
    in_part core && run desktop-files sh -c 'desktop-file-validate dist/linux/com.simota.noa.desktop &&
      appstreamcli validate --no-net dist/linux/com.simota.noa.metainfo.xml'
  fi
elif [ "${#changed[@]}" -gt 0 ]; then
  pkgs=() hook=0 skill=0 reg=0 bnd=0 dgd=0 dash=0 rb=0 wp=0 disc=0 comp=0 rev=0 ver=0 tsk=0 scf=0 wf=0 emb=0 use=0 wgh=0
  for path in "${changed[@]}"; do
    p=$(package_of "$path"); [ -n "$p" ] && pkgs+=("$p")
    case $path in widgets/agent-dashboard/*) dash=1 ;; esac
    case $path in widgets/repo-browser/*) rb=1 ;; esac
    case $path in widgets/web-preview/* | skills/noa-web-preview/*) wp=1 ;; esac
    case $path in widgets/discussion/*) disc=1 ;; esac
    case $path in widgets/competition/*) comp=1 ;; esac
    case $path in widgets/review/*) rev=1 ;; esac
    case $path in widgets/verify/*) ver=1 ;; esac
    # The tasks widget's tests read the noa-tasks skill's examples (AC-9).
    case $path in widgets/tasks/* | skills/noa-tasks/*) tsk=1 ;; esac
    # The scaffold widget's parity test reads the checker's fixture repos and
    # the registry it round-trips.
    case $path in widgets/scaffold/* | scripts/tests/fixtures/widget-registration/* | dev/scaffold/*) scf=1 ;; esac
    case $path in widgets/workflow/*) wf=1 ;; esac
    case $path in widgets/ember/*) emb=1 ;; esac
    case $path in widgets/agent-usage/*) use=1 ;; esac
    case $path in widgets/widget-host/* | .noa-widgets/* | skills/noa-widgets/* | skills/noa-widget-creator/*) wgh=1 ;; esac
    case $path in scripts/noa-agent-hook.py | scripts/test_noa_agent_hook.py) hook=1 ;; esac
    case $path in scripts/install-agent-skill.sh | scripts/test_install_agent_skill.py | scripts/tests/test_skill_scripts.py | scripts/tests/test_noa_factory_skill.py | skills/*) skill=1 ;; esac
    case $path in scripts/check-widget-registration.py | scripts/tests/* | dev/scaffold/*) reg=1 ;; esac
    case $path in scripts/check-boundaries.py | scripts/tests/test_check_boundaries.py) bnd=1 ;; esac
    case $path in scripts/check-diff-guards.py | scripts/tests/test_check_diff_guards.py) dgd=1 ;; esac
  done
  if [ "${#pkgs[@]}" -gt 0 ]; then
    # The changed packages plus every workspace package that depends on them.
    related=$(for p in $(printf '%s\n' "${pkgs[@]}" | sort -u); do
      cargo tree --workspace --locked -i "$p" -e normal,dev --prefix none -f '{p}' 2>/dev/null | awk '{print $1}'
    done | sort -u)
    args=(); for p in $related; do args+=(-p "$p"); done
    echo "verify: related packages: $(echo $related)"
    [ "$os" = Linux ] && run clippy cargo clippy --locked --all-targets "${args[@]}" -- -D warnings
    run test cargo test --locked "${args[@]}"
    # Without a widget's package list, run its check rather than skip it.
    if uses=$(widget_uses "$dashboard"); then
      for p in "${pkgs[@]}"; do grep -qx "$p" <<<"$uses" && dash=1; done
    else
      echo "verify: cannot list the dashboard's packages; checking it anyway"
      dash=1
    fi
    if uses=$(widget_uses "$browser"); then
      for p in "${pkgs[@]}"; do grep -qx "$p" <<<"$uses" && rb=1; done
    else
      echo "verify: cannot list the repo browser's packages; checking it anyway"
      rb=1
    fi
    if uses=$(widget_uses "$web_preview"); then
      for p in "${pkgs[@]}"; do grep -qx "$p" <<<"$uses" && wp=1; done
    else
      echo "verify: cannot list the web preview's packages; checking it anyway"
      wp=1
    fi
    if uses=$(widget_uses "$discussion"); then
      for p in "${pkgs[@]}"; do grep -qx "$p" <<<"$uses" && disc=1; done
    else
      echo "verify: cannot list the discussion's packages; checking it anyway"
      disc=1
    fi
    if uses=$(widget_uses "$competition"); then
      for p in "${pkgs[@]}"; do grep -qx "$p" <<<"$uses" && comp=1; done
    else
      echo "verify: cannot list the competition's packages; checking it anyway"
      comp=1
    fi
    if uses=$(widget_uses "$review"); then
      for p in "${pkgs[@]}"; do grep -qx "$p" <<<"$uses" && rev=1; done
    else
      echo "verify: cannot list the review's packages; checking it anyway"
      rev=1
    fi
    if uses=$(widget_uses "$verify"); then
      for p in "${pkgs[@]}"; do grep -qx "$p" <<<"$uses" && ver=1; done
    else
      echo "verify: cannot list the verify's packages; checking it anyway"
      ver=1
    fi
    if uses=$(widget_uses "$tasks"); then
      for p in "${pkgs[@]}"; do grep -qx "$p" <<<"$uses" && tsk=1; done
    else
      echo "verify: cannot list the tasks' packages; checking it anyway"
      tsk=1
    fi
    if uses=$(widget_uses "$scaffold"); then
      for p in "${pkgs[@]}"; do grep -qx "$p" <<<"$uses" && scf=1; done
    else
      echo "verify: cannot list the scaffold's packages; checking it anyway"
      scf=1
    fi
    if uses=$(widget_uses "$workflow"); then
      for p in "${pkgs[@]}"; do grep -qx "$p" <<<"$uses" && wf=1; done
    else
      echo "verify: cannot list the workflow's packages; checking it anyway"
      wf=1
    fi
    if uses=$(widget_uses "$ember"); then
      for p in "${pkgs[@]}"; do grep -qx "$p" <<<"$uses" && emb=1; done
    else
      echo "verify: cannot list Ember's packages; checking it anyway"
      emb=1
    fi
    if uses=$(widget_uses "$usage"); then
      for p in "${pkgs[@]}"; do grep -qx "$p" <<<"$uses" && use=1; done
    else
      echo "verify: cannot list the agent usage's packages; checking it anyway"
      use=1
    fi
    if uses=$(widget_uses "$widget_host"); then
      for p in "${pkgs[@]}"; do grep -qx "$p" <<<"$uses" && wgh=1; done
    else
      echo "verify: cannot list the widget host's packages; checking it anyway"
      wgh=1
    fi
  fi
  [ "$dash" = 1 ] && run dashboard widget_check "$dashboard"
  [ "$rb" = 1 ] && run browser widget_check "$browser"
  [ "$wp" = 1 ] && run web-preview widget_check "$web_preview"
  [ "$disc" = 1 ] && run discussion widget_check "$discussion"
  [ "$comp" = 1 ] && run competition widget_check "$competition"
  [ "$rev" = 1 ] && run review widget_check "$review"
  [ "$ver" = 1 ] && run verify widget_check "$verify"
  [ "$tsk" = 1 ] && run tasks usage_check "$tasks"
  [ "$scf" = 1 ] && run scaffold usage_check "$scaffold"
  [ "$wf" = 1 ] && run workflow usage_check "$workflow"
  [ "$emb" = 1 ] && run ember usage_check "$ember"
  [ "$use" = 1 ] && run usage usage_check "$usage"
  [ "$wgh" = 1 ] && run widget-host usage_check "$widget_host"
  [ "$hook" = 1 ] && run hook-test python3 -I -B scripts/test_noa_agent_hook.py
  [ "$skill" = 1 ] && run skill-install-test python3 -I -B scripts/test_install_agent_skill.py
  [ "$skill" = 1 ] && run skill-scripts-test python3 -B -m unittest discover -s scripts/tests -p 'test_skill_scripts.py'
  [ "$skill" = 1 ] && run factory-skill-test python3 -B -m unittest discover -s scripts/tests -p 'test_noa_factory_skill.py'
  [ "$reg" = 1 ] && run registration-test python3 -I -B -m unittest discover -s scripts/tests -p 'test_check_widget_registration.py'
  [ "$bnd" = 1 ] && run boundaries-test python3 -I -B -m unittest discover -s scripts/tests -p 'test_check_boundaries.py'
  [ "$dgd" = 1 ] && run diff-guards-test python3 -I -B -m unittest discover -s scripts/tests -p 'test_check_diff_guards.py'
fi

summary="verify: ok"; [ "${#failed[@]}" -gt 0 ] && summary="verify: FAILED: ${failed[*]}"
[ "$full" = 1 ] && [ -z "$part" ] && [ -z "$(git status --porcelain)" ] && echo "$summary" >".verify/baseline-$(git rev-parse HEAD)"
not_covered="GUI behaviour and visual parity (by hand), GPU pixel checks when no adapter is present (their validation runs on wgpu's noop backend)"
[ "$os" = Linux ] || not_covered="clippy and desktop-file validation (Linux only, as in CI), $not_covered"
[ "$os" = Darwin ] || not_covered="the tests of the widgets that expect macOS's fonts (macOS only; they are built), the web preview's MP4 and memory tests (macOS only), $not_covered"
[ -n "$part" ] && not_covered="the checks outside --part $part, $not_covered"
echo "not covered: $not_covered"
echo "$summary"
[ "${#failed[@]}" -eq 0 ]
