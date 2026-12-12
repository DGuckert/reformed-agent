"""Contracts for docker/entrypoint.sh."""

from __future__ import annotations

from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parent.parent
ENTRYPOINT = REPO_ROOT / "docker" / "entrypoint.sh"


def test_compatibility_shim_delegates_all_arguments_to_the_native_entrypoint() -> None:
    text = ENTRYPOINT.read_text()
    assert 'bin="/usr/local/bin/hermes-entrypoint"' in text
    assert '[ -x "$bin" ] || bin="hermes-entrypoint"' in text
    assert text.strip().endswith('exec "$bin" "$@"')


def test_image_uses_the_native_entrypoint_under_tini() -> None:
    image = (REPO_ROOT / "Dockerfile").read_text()
    assert 'ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/hermes-entrypoint"]' in image
