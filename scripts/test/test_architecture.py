"""Guard production dependency boundaries, including target-specific dependencies."""
import json
from pathlib import Path
import subprocess
import unittest


class WorkspaceArchitecture(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        metadata = subprocess.check_output(
            ["cargo", "metadata", "--format-version", "1", "--no-deps", "--locked"],
            cwd=Path(__file__).resolve().parents[2],
        )
        cls.graph = {
            package["name"]: {
                dep["name"] for dep in package["dependencies"] if dep["kind"] != "dev"
            }
            for package in json.loads(metadata)["packages"]
        }

    def reachable(self, package):
        todo = [package]
        seen = set()
        while todo:
            for dep in self.graph.get(todo.pop(), ()):
                if dep not in seen:
                    seen.add(dep)
                    todo.append(dep)
        return seen

    def test_gpui_only_in_desktop(self):
        desktop = {"ui", "views", "alacrterm"}
        for package in self.graph.keys() - desktop:
            deps = self.reachable(package)
            forbidden = desktop | {name for name in deps if name.startswith("gpui")}
            self.assertFalse(deps & forbidden, (package, deps & forbidden))

    def test_domain_and_transport_boundaries(self):
        transport = {"runtime", "ssh", "russh", "russh-sftp", "remote_files"}
        for package in ("terminal_core", "shell", "host_info", "completion",
                        "settings", "sessions", "foundation"):
            self.assertFalse(self.reachable(package) & transport, package)
        self.assertFalse(self.reachable("ssh") & {"remote_files", "runtime"})
        self.assertNotIn("runtime", self.reachable("remote_files"))

    def test_views_are_desktop_leaves(self):
        self.assertIn("views", self.graph["alacrterm"])
        self.assertNotIn("views", self.reachable("ui"))
        self.assertIn("ui", self.graph["views"])
        self.assertNotIn("alacrterm", self.reachable("views"))

    def test_view_module_boundaries(self):
        root = Path(__file__).resolve().parents[2] / "crates/views/src"
        modules = ("editor", "files", "terminal", "monitor", "sessions")
        for path in root.rglob("*.rs"):
            if path == root / "lib.rs":
                continue
            module = path.relative_to(root).parts[0].split(".")[0]
            source = path.read_text(encoding="utf-8")
            with self.subTest(path=path):
                self.assertNotIn("pub(crate)", source)
                for other in set(modules) - {module}:
                    self.assertNotRegex(source, rf"\b(?:crate|super)::{other}\b")
                if module in ("editor", "files"):
                    # Unit tests construct SSH parameters for mock endpoints.
                    production = source.partition("#[cfg(test)]\nmod tests {")[0]
                    self.assertNotRegex(production, r"\b(?:ssh|russh|russh_sftp|runtime)::")
