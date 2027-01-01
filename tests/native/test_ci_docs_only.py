import importlib.util
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / "scripts/ci-docs-only.py"
spec = importlib.util.spec_from_file_location("ci_docs_only", SCRIPT)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


def test_only_documentation_is_exempt():
    assert module.docs_only(b"README.md\0docs/sub/guide.md\0")
    assert module.docs_only(b"docs/guide\nname.md\0")
    assert not module.docs_only(b"docs/guide.md\0src/main.rs\0")
    assert not module.docs_only(b"crates/herder/src/fixture.md\0")
    assert not module.docs_only(b"docs/config.toml\0")
    assert not module.docs_only(b"docs/guide.md")
    assert not module.docs_only(b"")
