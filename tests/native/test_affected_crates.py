import importlib.util
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "affected_crates", Path(__file__).resolve().parents[2] / "scripts" / "affected-crates.py")
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)

DEPS = {"herder": set(), "herder-http": {"herder"}, "herder-compat": {"herder"}, "cd-updater-core": set()}


class AffectedCrates(unittest.TestCase):
    def test_parse_path_deps(self):
        self.assertEqual(m.parse_path_deps('herder = { path = "../herder" }\n[[bin]]\npath = "src/main.rs"'), {"herder"})

    def test_leaf_change_only_itself(self):
        self.assertEqual(m.affected(["crates/herder-http/src/a.rs"], DEPS), ["herder-http"])

    def test_base_change_pulls_dependents(self):
        self.assertEqual(m.affected(["crates/herder/src/a.rs"], DEPS), ["herder", "herder-compat", "herder-http"])

    def test_no_rust_change(self):
        self.assertEqual(m.affected(["src/a.ts", "README.md"], DEPS), [])

    def test_global_file_means_all(self):
        self.assertEqual(len(m.affected(["rust-toolchain.toml"], DEPS)), 4)

    def test_ci_workflow_change_runs_every_crate(self):
        self.assertEqual(len(m.affected([".github/workflows/fleet-session.yml"], DEPS)), 4)

    def test_model_figure_data_and_schema_run_existing_herder_unit_tests(self):
        for path in (
            "crates/herder/model-figures/example--v1.json",
            "crates/herder/build.rs",
            "crates/herder/src/application/coordination/model_figures.rs",
            "crates/herder/src/application/coordination/model_figures/export.rs",
        ):
            self.assertIn("herder", m.affected([path], DEPS))
        root = Path(__file__).resolve().parents[2]
        workflows = root / ".github/workflows"
        fleet = (workflows / "fleet-session.yml").read_text()
        fast = fleet.split("  rust-fast:\n", 1)[1]
        self.assertIn('cargo test --locked --manifest-path "$m" --lib --bins', fast)
        self.assertIn('cargo test --locked --manifest-path "$m" $lib --bins', fast)
        self.assertFalse((workflows / "model-figures.yml").exists(),
                         "model validation already runs in the herder library lane")

    def test_prefix_is_not_substring(self):
        self.assertEqual(m.affected(["crates/herder-extra/x.rs"], DEPS), [])


if __name__ == "__main__":
    unittest.main()
