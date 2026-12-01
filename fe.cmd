@echo off
rem FatEngine developer CLI. Usage: fe <command> [options]   (fe --help)
rem Sync the tools environment first; if that fails (on Windows a running fe.exe, such as an
rem older MCP broker, cannot be replaced), keep going with the environment as it is.
uv sync --quiet --project "%~dp0tools\py" 2>nul || 1>&2 echo fe: could not sync tools\py ^(a running fe.exe?^); using the current environment
uv run --no-sync --quiet --project "%~dp0tools\py" fe %*
