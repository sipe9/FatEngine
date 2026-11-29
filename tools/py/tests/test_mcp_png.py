import struct
import zlib
from pathlib import Path

import pytest

from fetools import pngdec
from fetools.errors import FeError
from fetools.mcpclient import Discovery, ToolResult, _parse_body  # pyright: ignore[reportPrivateUsage]


def _chunk(kind: bytes, body: bytes) -> bytes:
    crc = zlib.crc32(kind + body) & 0xFFFFFFFF
    return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", crc)


def _png_rgba(width: int, rows: list[tuple[int, bytes]]) -> bytes:
    """rows: (filter type, filtered scanline bytes)."""
    header = struct.pack(">IIBBBBB", width, len(rows), 8, 6, 0, 0, 0)
    raw = b"".join(bytes([kind]) + line for kind, line in rows)
    return (
        b"\x89PNG\r\n\x1a\n"
        + _chunk(b"IHDR", header)
        + _chunk(b"IDAT", zlib.compress(raw))
        + _chunk(b"IEND", b"")
    )


def test_decode_unfiltered_and_sub_filtered_rows() -> None:
    red, green = bytes([255, 0, 0, 255]), bytes([0, 255, 0, 255])
    # Row 0 unfiltered: red, green. Row 1 "Sub": first pixel red, second = green - red (mod 256).
    sub_second = bytes((g - r) & 0xFF for g, r in zip(green, red, strict=True))
    data = _png_rgba(2, [(0, red + green), (1, red + sub_second)])
    picture = pngdec.decode(data)
    assert (picture.width, picture.height) == (2, 2)
    assert picture.pixel(1, 0) == (0, 255, 0, 255)
    assert picture.pixel(1, 1) == (0, 255, 0, 255)


def test_decode_rejects_non_png() -> None:
    with pytest.raises(FeError):
        pngdec.decode(b"GIF89a....")


def test_sse_body_with_priming_event() -> None:
    body = (
        "data: \nid: 0/1\nretry: 3000\n\n"
        'data: {"jsonrpc":"2.0","id":3,"result":{"ok":true}}\nid: 1/1\n\n'
    )
    message = _parse_body("text/event-stream", body, 3)
    assert message == {"jsonrpc": "2.0", "id": 3, "result": {"ok": True}}
    assert _parse_body("text/event-stream", "data: \nretry: 3000\n\n", 3) is None
    assert _parse_body("application/json", '{"id": 1}', 1) == {"id": 1}
    assert _parse_body("application/json", "", 1) is None


def test_tool_result_helpers() -> None:
    result = ToolResult(
        content=[
            {"type": "image", "data": "aGk=", "mimeType": "image/png"},
            {"type": "text", "text": '{"width": 2}'},
        ],
        is_error=False,
    )
    assert result.image_png() == b"hi"
    assert result.json() == {"width": 2}


def test_discovery_file(tmp_path: Path) -> None:
    path = tmp_path / "a.json"
    path.write_text(
        '{"format": "fe.agent", "version": 1, "pid": 7, "project": "P", "mode": "packaged",'
        ' "url": "http://127.0.0.1:1/mcp", "token": "t", "tier": "interact"}',
        encoding="utf-8",
    )
    discovery = Discovery.load(path)
    assert (discovery.pid, discovery.token, discovery.mode) == (7, "t", "packaged")
    path.write_text('{"format": "other"}', encoding="utf-8")
    with pytest.raises(FeError):
        Discovery.load(path)
