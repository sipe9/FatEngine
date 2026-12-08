@echo off
rem D-011 physics spike: fetch the pinned Box3D sources into vendor\ (gitignored).
rem Jolt is vendored in third_party\jolt.
rem Keep the tags in step with build.rs.
setlocal
cd /d "%~dp0"
if not exist vendor mkdir vendor
if not exist vendor\box3d git clone --depth 1 --branch v0.1.0 https://github.com/erincatto/box3d vendor\box3d || exit /b 1
echo Sources are in %~dp0vendor. Run: cargo run -p fe_physics_spike --release
