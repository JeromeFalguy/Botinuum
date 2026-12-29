"""Local stdio MCP fixture for pinned real-engine smoke tests.

This script's subprocess entry point validates explicit environment forwarding
and then execs the existing MCP server with a separate throwaway todo.
"""
import json
import os
from pathlib import Path
import sys


def add_bot_tools(bot, binary, env):
    config_path = bot / "bot.json"
    cfg = json.loads(config_path.read_text(encoding="utf-8"))
    cfg["mcpServers"] = {
        "inventory": {
            "command": sys.executable,
            "args": [str(Path(__file__).resolve()), str(binary)],
            "envFrom": {"INVENTORY_TOKEN": "BOTINUUM_TEST_MCP_TOKEN"},
        }
    }
    config_path.write_text(json.dumps(cfg), encoding="utf-8")
    env["BOTINUUM_TEST_MCP_TOKEN"] = "mock-env-ref-value"
    skill = bot / "skills" / "inventory"
    skill.mkdir(parents=True)
    (skill / "SKILL.md").write_text("BOT_SKILL_INVENTORY_SENTINEL", encoding="utf-8")


def assert_bot_tools(bodies, work):
    assert (work / "mcp-fixture-started").is_file(), "The real MCP server was not started"
    for body in bodies:
        assert "BOT_SKILL_INVENTORY_SENTINEL" in body, "Bot skill missing"
        # Claude can defer MCP tool discovery through its native ToolSearch;
        # Codex normally lists individual function tools in the model request.
        assert "inventory" in body, "Selected MCP inventory server missing"
        assert "mock-env-ref-value" not in body, "MCP credential reached model context"


if __name__ == "__main__":
    assert os.environ.get("INVENTORY_TOKEN") == "mock-env-ref-value", "Explicit env ref missing"
    assert not any(key.startswith("BOTINUUM_MCP_") for key in os.environ), "Alias leaked into server"
    with Path("mcp-fixture-started").open("a", encoding="utf-8") as marker:
        marker.write("started\n")
    binary = sys.argv[1]
    os.execv(binary, [binary, "--db", str(Path.cwd() / "inventory.sqlite"),
                      "--bot", "inventory", "todo-mcp"])
