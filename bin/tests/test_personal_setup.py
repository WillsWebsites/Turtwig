"""Check local account detection without contacting providers or touching credentials."""
import runpy
import unittest
from pathlib import Path
from unittest.mock import patch


class PersonalSetup(unittest.TestCase):
    def test_status_only(self):
        check = runpy.run_path(str(Path(__file__).resolve().parents[1] / "setup"))["check_personal"]
        calls = []

        def status(cmd, timeout):
            calls.append(cmd)
            return (0, '{"loggedIn": false, "email":"private"}', "private")

        with patch("shutil.which", side_effect=lambda tool: tool != "gh"), patch.dict(check.__globals__, run=status):
            self.assertEqual(check(), {
                "codex": {"installed": True, "signed_in": True},
                "claude": {"installed": True, "signed_in": False},
                "gh": {"installed": False, "signed_in": False},
            })
        self.assertEqual(calls, [["codex", "login", "status"], ["claude", "auth", "status"]])

    def test_github_and_claude_without_codex(self):
        check = runpy.run_path(str(Path(__file__).resolve().parents[1] / "setup"))["check_personal"]
        with patch("shutil.which", return_value=True), patch.dict(check.__globals__, run=lambda cmd, timeout:
                (int(cmd[0] == 'codex'), '{"loggedIn":true}', "")):
            facts = check()
        self.assertTrue(facts["gh"]["signed_in"])
        self.assertTrue(facts["claude"]["signed_in"])
        self.assertFalse(facts["codex"]["signed_in"])
