from fetools.lfs import parse_check_attr_z, violations


def test_parse_check_attr_z() -> None:
    out = "a.png\0filter\0lfs\0b.md\0filter\0unspecified\0"
    assert parse_check_attr_z(out) == {"a.png": "lfs", "b.md": "unspecified"}


def test_lfs_pattern_file_must_be_in_lfs() -> None:
    problems = violations(
        ["a.png", "b.png"],
        {"a.png": "lfs", "b.png": "lfs"},
        lfs_files={"a.png"},
        sizes={"a.png": 10, "b.png": 10},
    )
    assert problems == ["b.png: matches an LFS pattern but is committed as a plain blob"]


def test_large_plain_files_are_rejected() -> None:
    problems = violations(
        ["big.bin", "small.md"],
        {"big.bin": "unspecified", "small.md": "unspecified"},
        lfs_files=set(),
        sizes={"big.bin": 2 * 1024 * 1024, "small.md": 100},
        max_plain=1024 * 1024,
    )
    assert len(problems) == 1
    assert problems[0].startswith("big.bin")
