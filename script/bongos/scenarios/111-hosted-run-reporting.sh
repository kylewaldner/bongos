# Scenario for feature 111-hosted-run-reporting. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), with set -euo pipefail, RUN and the helpers of lib.sh. Debug builds only.
#
# Hosted run reporting needs a forge, and this harness has no network, so the scenario drives the
# crate-level tests that run each case against a fake forge, a fake queue and a local project
# repository, with the clocks pinned. Each stage runs the tests of one promise by exact name and the
# run stops at the first that fails:
#   1. a timed-out trigger run plus a health pass give one item and one alert naming the reason, and
#      a trigger run ended by the job's own deadline gives one item;
#   2. a failed spread checks run's item names its failing tests and slices;
#   3. a 40 KiB record writes and reads back, and one over the limit is refused naming the log and the
#      limit;
#   4. the generated warm file has the install step with no secret env, and the lane file places a
#      clone-relative cache before restoring it.
# The three settings are on in the shipped defaults (github_lanes.run_reporting, github_lanes.warm_setup
# and workflows.record_limit_bytes of 65536); a stage that needs them off sets them in its own test.
# The scenario writes no file and leaves the app quit.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 111-hosted-run-reporting skipped under BONGOS_STOCK=1: the stock run has no hosted lanes"
  return 0
fi

run_tests() {
  local stage=$1 name
  shift
  for name in "$@"; do
    say "smoke: 111 stage $stage: $name"
    BONGOS_TEST_FILTER="$name" script/bongos/test >"$RUN/111-$stage.log" 2>&1 \
      || { echo "bongos: scenario 111 stage $stage failed: $name" >&2; tail -n 40 "$RUN/111-$stage.log" >&2; exit 1; }
  done
}

run_tests 1 \
  a_trigger_run_filed_by_health_first_folds_with_the_trigger_filing_into_one_item \
  a_trigger_filing_first_is_folded_into_by_the_health_filing \
  a_time_limit_cancel_of_a_trigger_run_is_filed_as_the_hosted_run \
  job_at_its_deadline_sets_the_time_limit_cancels_the_live_run_and_gives_back
run_tests 2 a_failed_checks_run_files_its_failing_tests
run_tests 3 \
  a_40_kib_record_lands_and_reads_back_identical_with_the_setting_raised \
  a_record_over_the_setting_is_refused_naming_the_log_and_the_limit
run_tests 4 \
  generate_warm_install_step_carries_no_secret_env \
  generate_warm_setup_lane_and_fan_restore_a_clone_relative_cache_after_a_place_step

say "smoke: scenario 111-hosted-run-reporting passed"
