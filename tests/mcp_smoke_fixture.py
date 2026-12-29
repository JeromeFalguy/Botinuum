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


def namespace_child(tools, namespace, name):
    """Pinned Codex 0.149 represents MCP tools as namespace children.

    See https://github.com/openai/codex/blob/rust-v0.149.0/codex-rs/core/tests/common/responses.rs
    """
    return next((child for tool in tools
                 if tool.get("type") == "namespace" and tool.get("name") == namespace
                 for child in tool.get("tools", [])
                 if child.get("type") == "function" and child.get("name") == name), None)


def has_tool_search(body):
    return any(tool.get("type") == "tool_search" or tool.get("name") == "tool_search"
               for tool in body.get("tools", []))


def assert_codex_mcp_surface(body):
    # Search-capable Codex models defer MCP declarations until tool_search.
    # The real namespace/call/approval proof runs in codex_interactive_smoke.
    for server in ("inventory", "botinuum_todo"):
        assert namespace_child(body.get("tools", []), f"mcp__{server}", "add") or has_tool_search(body), (
            server, [(tool.get("type"), tool.get("name")) for tool in body.get("tools", [])]
        )
