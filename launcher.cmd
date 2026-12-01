@echo off
rem Opens the FatEngine launcher window (fe launcher): launch maps with feature toggles and
rem debug views, run golden and GPU tests. Double-click it, or run it from a terminal.
setlocal
set "ROOT=%~dp0"
rem Bring the tools environment up to date; a running fe.exe (an older MCP broker) may block it.
uv sync --quiet --project "%ROOT%tools\py" 2>nul
set "PYW=%ROOT%tools\py\.venv\Scripts\pythonw.exe"
if exist "%PYW%" (
    rem Without a console window: the launcher shows the output of everything it runs.
    start "FatEngine launcher" "%PYW%" -m fetools launcher %*
) else (
    call "%ROOT%fe.cmd" launcher %*
)
