#!/bin/sh
# The unit tests (2026-12-24), as the workflows run them: sh tools/release/test.sh [cargo arguments].
# The public repository holds no game data; without data/out these tests, which race the game's cars,
# are left out.  (They are named here instead of skipping themselves because their file is part of the
# engine fingerprint: changing it would drop every cached result.)
set -eu
cd "$(dirname "$0")/../../engine"
set -- test --release --locked -p csr2-core "$@" --lib --bin motion-csr --
if [ ! -f ../data/out/index.json ]; then
    echo "no game data in this checkout: the tests that need it are left out"
    for t in \
        car_repository::native_build_tests::data_fingerprint_is_car_scoped \
        car_repository::native_build_tests::performance_twins_share_a_fingerprint \
        optimizer_request::tests::cc850_stock_transmission_finds_early_shift_launch_basin \
        optimizer_request::tests::event_milestone_schemes_resolve \
        optimizer_request::tests::milestone_super_rarity_is_reported_from_its_level_on \
        optimizer_request::tests::parallel_tune_refinement_matches_serial_result \
        optimizer_request::tests::tweakers_gear_clutch_boundaries_and_trace \
        optimizer_request::tests::tweakers_individual_fusions_and_nonfinish \
        optimizer_request::tests::tweakers_replays_known_cc850_inputs_without_search
    do
        set -- "$@" --skip "$t"
    done
fi
exec cargo "$@"
