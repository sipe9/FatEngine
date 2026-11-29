@echo off
rem FatEngine developer CLI. Usage: fe <command> [options]   (fe --help)
uv run --quiet --project "%~dp0tools\py" fe %*
