from fetools.runner import EXIT_DATA, RunResult, clean_exit_problems, failure_problems

OK_LOG = "2026 INFO fe_game: shutdown complete ticks=60\n"


def test_clean_exit_with_logs() -> None:
    result = RunResult(0, OK_LOG, "", 0.1)
    assert clean_exit_problems(result, ticks=60, expect_logs=True) == []


def test_clean_exit_detects_problems() -> None:
    result = RunResult(1, "2026 ERROR fe_game: boom\n", "", 0.1)
    problems = clean_exit_problems(result, ticks=60, expect_logs=True)
    assert len(problems) == 3


def test_shipping_must_be_silent() -> None:
    assert clean_exit_problems(RunResult(0, "", "", 0.1), ticks=60, expect_logs=False) == []
    assert clean_exit_problems(RunResult(0, OK_LOG, "", 0.1), ticks=60, expect_logs=False)


def test_failure_expectations() -> None:
    result = RunResult(EXIT_DATA, "ERROR packaged content missing: x\n", "", 0.1)
    assert failure_problems(result, exit_code=EXIT_DATA, needle="content missing") == []
    panicked = RunResult(101, "thread 'main' panicked at x", "", 0.1)
    assert len(failure_problems(panicked, exit_code=EXIT_DATA, needle="content")) == 3
