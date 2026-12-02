"""`fe launcher`: a window to launch maps with feature toggles and run tests (tkinter).

The Run tab lists curated scenarios (`fetools.scenarios`) and every map of the project; picking
one fills the toggles, and Launch runs `fe run` with them. The Tests tab runs single golden tests
and GPU test files. Output from everything started here streams into the pane at the bottom.
The command line of each action is shown, to copy into a terminal. Settings are remembered
(`launcher.settings_path()`).
"""

from __future__ import annotations

import contextlib
import os
import queue
import subprocess
import sys
import threading
import time
import tkinter as tk
import tkinter.font as tkfont
import webbrowser
from collections.abc import Callable, Sequence
from pathlib import Path
from tkinter import ttk

from fetools import launcher as model
from fetools.scenarios import SCENARIOS, MapInfo, Scenario, discover_maps

# Jobs get their own process group (Stop all ends their trees) and no console window: their
# output streams into the launcher, which may itself run without a console (launcher.cmd).
_CREATION_FLAGS = getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0) | getattr(
    subprocess, "CREATE_NO_WINDOW", 0
)


class Jobs:
    """Processes started from the window; their output goes to a queue the window drains."""

    def __init__(self) -> None:
        self.lines: queue.Queue[str] = queue.Queue()
        self.running: dict[int, tuple[str, subprocess.Popen[str]]] = {}
        self._lock = threading.Lock()

    def start(
        self,
        label: str,
        cmd: Sequence[str],
        cwd: Path,
        env: dict[str, str] | None = None,
        on_exit: Callable[[int], None] | None = None,
    ) -> None:
        self.lines.put(f"\n» [{label}] {subprocess.list2cmdline(list(cmd))}\n")
        full_env = {**os.environ, **(env or {})}
        try:
            p = subprocess.Popen(
                list(cmd),
                cwd=cwd,
                env=full_env,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                stdin=subprocess.DEVNULL,
                text=True,
                encoding="utf-8",
                errors="replace",
                creationflags=_CREATION_FLAGS,
            )
        except OSError as e:
            self.lines.put(f"[{label}] could not start: {e}\n")
            return
        with self._lock:
            self.running[p.pid] = (label, p)

        def pump() -> None:
            assert p.stdout is not None
            for line in p.stdout:
                self.lines.put(line)
            code = p.wait()
            with self._lock:
                self.running.pop(p.pid, None)
            self.lines.put(f"[{label}] exited with code {code}\n")
            if on_exit is not None:
                on_exit(code)

        threading.Thread(target=pump, daemon=True).start()

    def stop_all(self) -> None:
        with self._lock:
            jobs = list(self.running.values())
        for label, p in jobs:
            # The whole tree: `fe run` starts the game as a child.
            subprocess.run(
                ["taskkill", "/T", "/F", "/PID", str(p.pid)],
                capture_output=True,
                check=False,
            )
            self.lines.put(f"[{label}] stopped\n")

    def count(self) -> int:
        with self._lock:
            return len(self.running)


def _dpi_aware() -> None:
    """Sharp text on scaled Windows displays: Tk then sees the real DPI (sizes scale by `px`)."""
    if sys.platform == "win32":
        import ctypes  # noqa: PLC0415

        with contextlib.suppress(AttributeError, OSError):
            ctypes.windll.shcore.SetProcessDpiAwareness(1)  # system aware


# Colours that sv-ttk does not set: muted text and the output pane, per theme.
_PALETTE = {
    "dark": {"muted": "#9aa0a6", "text_bg": "#1c1c1c", "text_fg": "#e4e4e4"},
    "light": {"muted": "#5f6368", "text_bg": "#ffffff", "text_fg": "#1c1c1c"},
}


def _set_sv_theme(name: str) -> bool:
    """The Sun Valley ttk theme (Windows 11 look); False if sv-ttk is not installed."""
    try:
        import sv_ttk  # noqa: PLC0415  # pyright: ignore[reportMissingTypeStubs]
    except ImportError:
        return False
    sv_ttk.set_theme(name)  # pyright: ignore[reportUnknownMemberType]
    return True


def _dark_title_bar(win: tk.Tk, dark: bool) -> None:
    """Windows 10 20H1+ and 11: the title bar follows the theme."""
    if sys.platform != "win32":
        return
    import ctypes  # noqa: PLC0415

    with contextlib.suppress(AttributeError, OSError):
        hwnd = ctypes.windll.user32.GetParent(win.winfo_id())
        value = ctypes.c_int(1 if dark else 0)
        # DWMWA_USE_IMMERSIVE_DARK_MODE
        ctypes.windll.dwmapi.DwmSetWindowAttribute(hwnd, 20, ctypes.byref(value), 4)


def _pane(panes: ttk.PanedWindow, child: tk.Widget, weight: int) -> None:
    panes.add(child, weight=weight)  # pyright: ignore[reportUnknownMemberType]


def _choice(
    parent: tk.Misc, var: tk.StringVar, values: Sequence[str], width: int, editable: bool = False
) -> None:
    """A dropdown packed left in a field's row (`editable`: other values may be typed)."""
    ttk.Combobox(
        parent,
        textvariable=var,
        values=list(values),
        state="normal" if editable else "readonly",
        width=width,
    ).pack(side=tk.LEFT, padx=(0, 4))


class _Form:
    """Rows of label and field frame in a two-column grid."""

    def __init__(self, frame: ttk.Frame) -> None:
        self.frame = frame
        self.row = 0
        frame.columnconfigure(1, weight=1)

    def field(self, text: str) -> ttk.Frame:
        ttk.Label(self.frame, text=text).grid(row=self.row, column=0, sticky=tk.NW, pady=3)
        cell = ttk.Frame(self.frame)
        cell.grid(row=self.row, column=1, sticky=tk.EW, pady=3)
        self.row += 1
        return cell

    def separator(self) -> None:
        ttk.Separator(self.frame).grid(row=self.row, column=0, columnspan=2, sticky=tk.EW, pady=6)
        self.row += 1


class LauncherApp:
    def __init__(self, root_dir: Path, project_dir: Path) -> None:
        self.root_dir = root_dir
        self.project_dir = project_dir
        self.settings_file = model.settings_path()
        self.settings = model.load_settings(self.settings_file)
        self.jobs = Jobs()
        self.maps: list[MapInfo] = discover_maps(project_dir)
        self.scenario_by_iid: dict[str, Scenario] = {}
        self.test_by_iid: dict[str, model.TestEntry] = {}

        _dpi_aware()
        self.win = tk.Tk()
        self.win.title(f"FatEngine launcher: {project_dir.name}")
        # The engine's window icon (docs/brand); `default` also applies it to dialogs.
        with contextlib.suppress(tk.TclError):
            icon = root_dir / "engine/platform/assets/fatengine.ico"
            self.win.iconbitmap(default=str(icon))  # pyright: ignore[reportUnknownMemberType]
        # Pixel sizes below are at 96 DPI, scaled to the display's.
        self.scale = max(float(self.win.winfo_fpixels("1i")) / 96.0, 1.0)
        self.win.geometry(f"{self.px(1180)}x{self.px(820)}")
        self.win.minsize(self.px(900), self.px(600))
        self.win.protocol("WM_DELETE_WINDOW", self.close)

        self.themed = _set_sv_theme(self.settings.theme)
        self._scale_pixel_fonts()
        self.accent = "Accent.TButton" if self.themed else "TButton"
        self._build_vars()
        outer = ttk.PanedWindow(self.win, orient=tk.VERTICAL)
        outer.pack(fill=tk.BOTH, expand=True, padx=6, pady=6)
        notebook = ttk.Notebook(outer)
        _pane(outer, notebook, 3)
        notebook.add(self._build_run_tab(notebook), text="Run")
        notebook.add(self._build_tests_tab(notebook), text="Tests")
        _pane(outer, self._build_output(outer), 2)

        for var in self._all_vars():
            var.trace_add("write", self._changed)
        self.refresh_command()
        # Most of the height for the tabs, the rest for output.
        self.win.update_idletasks()
        outer.sashpos(0, round(self.win.winfo_height() * 0.68))  # pyright: ignore[reportUnknownMemberType]
        self.apply_theme(self.settings.theme)
        self.win.after(100, self.drain)

    def px(self, n: int) -> int:
        return round(n * self.scale)

    def _scale_pixel_fonts(self) -> None:
        """sv-ttk sizes its fonts in pixels (negative sizes), which ignores the display scale."""
        for name in tkfont.names(self.win):
            if name.startswith("SunValley"):
                font = tkfont.nametofont(name, self.win)
                size = int(font.cget("size"))
                if size < 0:
                    font.configure(size=round(size * self.scale))

    def apply_theme(self, name: str) -> None:
        """sv-ttk's theme plus what it leaves alone: row height, muted text, the output pane."""
        if self.themed:
            _set_sv_theme(name)
        self.settings.theme = name
        style = ttk.Style(self.win)
        # Tree rows do not follow the font by themselves: size them from the body font.
        body = "SunValleyBodyFont" if self.themed else "TkDefaultFont"
        line = tkfont.nametofont(body, self.win).metrics("linespace")
        style.configure("Treeview", rowheight=round(line * 1.6))
        colours = _PALETTE[name]
        style.configure("Muted.TLabel", foreground=colours["muted"])
        self.output.configure(
            background=colours["text_bg"],
            foreground=colours["text_fg"],
            insertbackground=colours["text_fg"],
            selectbackground="#2f6fd0",
            borderwidth=0,
            highlightthickness=0,
            padx=self.px(6),
            pady=self.px(4),
        )
        _dark_title_bar(self.win, name == "dark")

    def toggle_theme(self) -> None:
        self.apply_theme("light" if self.settings.theme == "dark" else "dark")

    # --- state ---------------------------------------------------------------------------------

    def _build_vars(self) -> None:
        o = self.settings.options
        self.v_map = tk.StringVar(value=o.map)
        self.v_target = tk.StringVar(value=o.target)
        self.v_config = tk.StringVar(value=o.config)
        self.v_scene_path = tk.StringVar(value=o.scene_path)
        self.v_shadows = tk.BooleanVar(value=o.shadows)
        self.v_occlusion = tk.BooleanVar(value=o.occlusion)
        self.v_software = tk.BooleanVar(value=o.software_raster)
        self.v_debug = tk.StringVar(value=o.debug_view)
        self.v_gpu = tk.StringVar(value=o.gpu)
        self.v_gpu_debug = tk.StringVar(value=o.gpu_debug)
        self.v_size = tk.StringVar(value=o.size)
        self.v_window = tk.StringVar(value=o.window)
        self.v_vsync = tk.BooleanVar(value=o.vsync)
        self.v_frames = tk.StringVar(value=str(o.frames))
        self.v_perf = tk.BooleanVar(value=o.perf_report)
        self.v_extra = tk.StringVar(value=o.extra)
        self.v_command = tk.StringVar()
        self.v_about = tk.StringVar()
        self.v_filter = tk.StringVar(value=self.settings.test_filter)
        self.v_hardware = tk.BooleanVar(value=self.settings.hardware_tests)
        self.v_test_command = tk.StringVar()
        self.v_status = tk.StringVar(value="ready")
        self.v_search = tk.StringVar()

    def _all_vars(self) -> list[tk.Variable]:
        return [
            self.v_map, self.v_target, self.v_config, self.v_scene_path, self.v_shadows,
            self.v_occlusion, self.v_software, self.v_debug, self.v_gpu, self.v_gpu_debug,
            self.v_size, self.v_window, self.v_vsync, self.v_frames, self.v_perf, self.v_extra,
            self.v_filter, self.v_hardware,
        ]  # fmt: skip

    def options(self) -> model.LaunchOptions:
        try:
            frames = max(int(self.v_frames.get() or 0), 0)
        except ValueError:
            frames = 0
        return model.LaunchOptions(
            map=self.v_map.get().strip(),
            target=self.v_target.get(),
            config=self.v_config.get(),
            scene_path=self.v_scene_path.get(),
            shadows=self.v_shadows.get(),
            occlusion=self.v_occlusion.get(),
            software_raster=self.v_software.get(),
            debug_view=self.v_debug.get(),
            gpu=self.v_gpu.get(),
            gpu_debug=self.v_gpu_debug.get(),
            size=self.v_size.get(),
            window=self.v_window.get(),
            vsync=self.v_vsync.get(),
            frames=frames,
            perf_report=self.v_perf.get(),
            extra=self.v_extra.get(),
        )

    def set_options(self, o: model.LaunchOptions) -> None:
        self.v_map.set(o.map)
        self.v_scene_path.set(o.scene_path)
        self.v_shadows.set(o.shadows)
        self.v_occlusion.set(o.occlusion)
        self.v_software.set(o.software_raster)
        self.v_debug.set(o.debug_view)
        self.v_extra.set(o.extra)

    def save(self) -> None:
        self.settings.options = self.options()
        self.settings.test_filter = self.v_filter.get()
        self.settings.hardware_tests = self.v_hardware.get()
        try:
            model.save_settings(self.settings_file, self.settings)
        except OSError as e:
            self.log(f"could not save settings: {e}\n")

    # --- run tab -------------------------------------------------------------------------------

    def _build_run_tab(self, parent: ttk.Notebook) -> ttk.Frame:
        tab = ttk.Frame(parent, padding=6)
        panes = ttk.PanedWindow(tab, orient=tk.HORIZONTAL)
        _pane(panes, self._build_scenario_list(panes), 3)
        right = ttk.Frame(panes, padding=(10, 0, 0, 0))
        _pane(panes, right, 2)
        self._build_options(right)

        # Bars pack before the stretching panes, so they keep their space when the window is short.
        bottom = ttk.Frame(tab)
        bottom.pack(side=tk.BOTTOM, fill=tk.X, pady=(6, 0))
        panes.pack(fill=tk.BOTH, expand=True)
        ttk.Entry(bottom, textvariable=self.v_command, state="readonly").pack(
            side=tk.LEFT, fill=tk.X, expand=True
        )
        ttk.Button(bottom, text="Copy", command=lambda: self.copy(self.v_command.get())).pack(
            side=tk.LEFT, padx=4
        )
        ttk.Button(bottom, text="Launch", command=self.launch, style=self.accent).pack(side=tk.LEFT)
        self.fill_scenarios()
        return tab

    def _build_scenario_list(self, parent: ttk.PanedWindow) -> ttk.Frame:
        left = ttk.Frame(parent)
        search = ttk.Frame(left)
        search.pack(fill=tk.X, pady=(0, 4))
        ttk.Label(search, text="Filter").pack(side=tk.LEFT)
        ttk.Entry(search, textvariable=self.v_search).pack(
            side=tk.LEFT, fill=tk.X, expand=True, padx=4
        )
        self.v_search.trace_add("write", self._search_changed)
        self.scenarios = ttk.Treeview(left, columns=("map",), show="tree headings", height=20)
        self.scenarios.heading("#0", text="Scenario")
        self.scenarios.heading("map", text="Map")
        self.scenarios.column("#0", width=self.px(420))
        self.scenarios.column("map", width=self.px(140))
        self.scenarios.pack(fill=tk.BOTH, expand=True)
        self.scenarios.bind("<<TreeviewSelect>>", lambda _e: self.pick_scenario())
        self.scenarios.bind("<Double-1>", lambda _e: self.launch())
        return left

    def _build_options(self, right: ttk.Frame) -> None:
        form = _Form(right)
        ttk.Combobox(
            form.field("Map"), textvariable=self.v_map, values=[m.name for m in self.maps]
        ).pack(fill=tk.X)
        build = form.field("Build")
        _choice(build, self.v_target, model.TARGETS, 11)
        _choice(build, self.v_config, model.CONFIGS, 12)
        _choice(form.field("Scene path"), self.v_scene_path, model.SCENE_PATHS, 14)
        _choice(form.field("Debug view"), self.v_debug, list(model.DEBUG_VIEWS), 22)
        feats = form.field("Features")
        for text, var in (
            ("Sun shadows", self.v_shadows),
            ("HZB occlusion", self.v_occlusion),
            ("Software raster", self.v_software),
        ):
            ttk.Checkbutton(feats, text=text, variable=var).pack(anchor=tk.W)
        form.separator()
        gpu = form.field("GPU")
        _choice(gpu, self.v_gpu, model.GPUS, 8, editable=True)
        ttk.Label(gpu, text="debug").pack(side=tk.LEFT, padx=(8, 2))
        _choice(gpu, self.v_gpu_debug, model.GPU_DEBUG, 7)
        win = form.field("Window")
        _choice(win, self.v_size, model.SIZES, 11, editable=True)
        _choice(win, self.v_window, model.WINDOWS, 11)
        ttk.Checkbutton(win, text="VSync", variable=self.v_vsync).pack(side=tk.LEFT, padx=4)
        frames = form.field("Frames")
        ttk.Spinbox(frames, textvariable=self.v_frames, from_=0, to=100000, width=8).pack(
            side=tk.LEFT
        )
        ttk.Label(frames, text="0 = until closed").pack(side=tk.LEFT, padx=4)
        ttk.Checkbutton(frames, text="Perf report", variable=self.v_perf).pack(side=tk.LEFT, padx=8)
        ttk.Entry(form.field("Extra args"), textvariable=self.v_extra).pack(fill=tk.X)
        about = ttk.Label(
            right, textvariable=self.v_about, wraplength=self.px(380), style="Muted.TLabel"
        )
        about.grid(row=form.row, column=0, columnspan=2, sticky=tk.EW, pady=(10, 0))

    def _changed(self, *_: object) -> None:
        self.refresh_command()

    def _search_changed(self, *_: object) -> None:
        self.fill_scenarios()

    def fill_scenarios(self) -> None:
        tree = self.scenarios
        tree.delete(*tree.get_children())
        self.scenario_by_iid.clear()
        needle = self.v_search.get().strip().lower()
        groups: dict[str, str] = {}
        rows: list[Scenario] = list(SCENARIOS)
        # Every map also gets a plain entry: the map with default settings.
        for m in self.maps:
            title = f"{m.name.rsplit('/', 1)[-1]}: {m.notes}" if m.notes else m.name
            rows.append(Scenario(f"map:{m.name}", title, m.name, group="All maps"))
        for s in rows:
            text = f"{s.title} {s.map} {' '.join(s.args)}".lower()
            if needle and needle not in text:
                continue
            if s.group not in groups:
                groups[s.group] = tree.insert("", tk.END, text=s.group, open=True)
            iid = tree.insert(groups[s.group], tk.END, text=s.title, values=(s.map,))
            self.scenario_by_iid[iid] = s
            if s.id == self.settings.scenario:
                tree.selection_set(iid)
                tree.see(iid)

    def pick_scenario(self) -> None:
        sel = self.scenarios.selection()
        if not sel or sel[0] not in self.scenario_by_iid:
            return
        s = self.scenario_by_iid[sel[0]]
        self.settings.scenario = s.id
        self.set_options(model.apply_scenario(self.options(), s))
        notes = next((m.notes for m in self.maps if m.name == s.map), "")
        args = " ".join(s.args)
        self.v_about.set(f"{s.title}\n{('Arguments: ' + args) if args else ''}\n\n{notes}")

    def perf_path(self, o: model.LaunchOptions) -> Path:
        stamp = time.strftime("%Y%m%d-%H%M%S")
        name = o.map.rsplit("/", 1)[-1]
        return self.root_dir / "test-results" / "launcher" / f"perf-{name}-{stamp}.json"

    def refresh_command(self) -> None:
        o = self.options()
        perf = self.perf_path(o) if o.perf_report else None
        self.v_command.set(subprocess.list2cmdline(self.display(model.run_command(o, perf))))
        entry = self.selected_test()
        if entry is not None:
            cmd = model.test_command(entry, self.v_filter.get())
            env = model.test_env(self.v_hardware.get() and entry.kind == "gpu")
            prefix = " ".join(f"{k}={v}" for k, v in env.items())
            line = subprocess.list2cmdline(self.display(cmd))
            self.v_test_command.set(f"{prefix} {line}".strip())

    def display(self, cmd: list[str]) -> list[str]:
        """A command as one would type it (`fe` instead of `python -m fetools`)."""
        if len(cmd) > 2 and cmd[1:3] == ["-m", "fetools"]:
            return ["fe", *cmd[3:]]
        return cmd

    def launch(self) -> None:
        o = self.options()
        if not o.map:
            self.log("pick a map first\n")
            return
        self.save()
        perf = self.perf_path(o) if o.perf_report else None
        if perf is not None:
            perf.parent.mkdir(parents=True, exist_ok=True)

        def done(code: int) -> None:
            if perf is not None and perf.is_file():
                self.jobs.lines.put("".join(f"{line}\n" for line in model.perf_summary(perf)))
                self.jobs.lines.put(f"perf report: {perf}\n")

        label = o.map.rsplit("/", 1)[-1]
        self.jobs.start(label, model.run_command(o, perf), self.root_dir, on_exit=done)

    # --- tests tab -----------------------------------------------------------------------------

    def _build_tests_tab(self, parent: ttk.Notebook) -> ttk.Frame:
        tab = ttk.Frame(parent, padding=6)
        self.tests = ttk.Treeview(tab, columns=("detail",), show="tree headings")
        self.tests.heading("#0", text="Test")
        self.tests.heading("detail", text="What it checks")
        self.tests.column("#0", width=self.px(260))
        self.tests.column("detail", width=self.px(700))
        self.tests.bind("<<TreeviewSelect>>", lambda _e: self.refresh_command())
        self.tests.bind("<Double-1>", lambda _e: self.run_test())
        golden = self.tests.insert(
            "", tk.END, text="Golden images (WARP, fe golden run --test)", open=True
        )
        for t in model.golden_tests(self.project_dir):
            iid = self.tests.insert(golden, tk.END, text=t.name, values=(t.detail,))
            self.test_by_iid[iid] = t
        gpu = self.tests.insert(
            "", tk.END, text="GPU tests (cargo test -p fe_gpu_tests --test)", open=True
        )
        for t in model.gpu_tests(self.root_dir):
            iid = self.tests.insert(gpu, tk.END, text=t.name, values=(t.detail,))
            self.test_by_iid[iid] = t

        # Bars pack before the stretching tree (bottom up), so they keep their space.
        opts = ttk.Frame(tab)
        opts.pack(side=tk.BOTTOM, fill=tk.X, pady=(6, 0))
        ttk.Label(opts, text="GPU test name filter").pack(side=tk.LEFT)
        ttk.Entry(opts, textvariable=self.v_filter, width=40).pack(side=tk.LEFT, padx=4)
        ttk.Checkbutton(
            opts, text="Local GPU instead of WARP (FE_TEST_GPU=hardware)", variable=self.v_hardware
        ).pack(side=tk.LEFT, padx=8)

        bottom = ttk.Frame(tab)
        bottom.pack(side=tk.BOTTOM, fill=tk.X, pady=(6, 0), before=opts)
        ttk.Entry(bottom, textvariable=self.v_test_command, state="readonly").pack(
            side=tk.LEFT, fill=tk.X, expand=True
        )
        ttk.Button(bottom, text="Copy", command=lambda: self.copy(self.v_test_command.get())).pack(
            side=tk.LEFT, padx=4
        )
        ttk.Button(bottom, text="Run selected", command=self.run_test, style=self.accent).pack(
            side=tk.LEFT
        )

        suites = ttk.Frame(tab)
        suites.pack(side=tk.BOTTOM, fill=tk.X, pady=(6, 0), before=bottom)
        ttk.Button(
            suites,
            text="All goldens",
            command=lambda: self.start_fe("goldens", ["golden", "run"]),
        ).pack(side=tk.LEFT)
        ttk.Button(
            suites,
            text="fe ci --quick",
            command=lambda: self.start_fe("ci", ["ci", "--quick"]),
        ).pack(side=tk.LEFT, padx=4)
        ttk.Button(
            suites,
            text="Golden report",
            command=lambda: self.open_file(self.root_dir / "test-results/golden/index.html"),
        ).pack(side=tk.LEFT, padx=4)
        ttk.Button(
            suites,
            text="Dashboard",
            command=lambda: self.open_file(self.root_dir / "test-results/dashboard/index.html"),
        ).pack(side=tk.LEFT)
        self.tests.pack(fill=tk.BOTH, expand=True)
        return tab

    def selected_test(self) -> model.TestEntry | None:
        sel = self.tests.selection() if hasattr(self, "tests") else ()
        return self.test_by_iid.get(sel[0]) if sel else None

    def run_test(self) -> None:
        entry = self.selected_test()
        if entry is None:
            self.log("pick a test first\n")
            return
        self.save()
        hardware = self.v_hardware.get() and entry.kind == "gpu"
        self.jobs.start(
            f"{entry.kind}:{entry.name}",
            model.test_command(entry, self.v_filter.get()),
            self.root_dir,
            env=model.test_env(hardware),
        )

    def start_fe(self, label: str, args: list[str]) -> None:
        self.jobs.start(label, model.fe_command(args), self.root_dir)

    def open_file(self, path: Path) -> None:
        if path.is_file():
            webbrowser.open(path.as_uri())
        else:
            self.log(f"not there yet: {path}\n")

    # --- output --------------------------------------------------------------------------------

    def _build_output(self, parent: ttk.PanedWindow) -> ttk.Frame:
        frame = ttk.Frame(parent)
        bar = ttk.Frame(frame)
        bar.pack(fill=tk.X)
        ttk.Label(bar, text="Output").pack(side=tk.LEFT)
        ttk.Label(bar, textvariable=self.v_status, style="Muted.TLabel").pack(side=tk.LEFT, padx=10)
        ttk.Button(bar, text="Stop all", command=self.jobs.stop_all).pack(side=tk.RIGHT)
        ttk.Button(bar, text="Light / dark", command=self.toggle_theme).pack(
            side=tk.RIGHT, padx=(0, 12)
        )
        ttk.Button(bar, text="Clear", command=lambda: self.output.delete("1.0", tk.END)).pack(
            side=tk.RIGHT, padx=4
        )
        body = ttk.Frame(frame)
        body.pack(fill=tk.BOTH, expand=True)
        self.output = tk.Text(body, height=8, wrap=tk.NONE, font=("Consolas", 9))
        scroll = ttk.Scrollbar(body, orient=tk.VERTICAL, command=self.output.yview)  # pyright: ignore[reportUnknownArgumentType, reportUnknownMemberType]
        self.output.configure(yscrollcommand=scroll.set)
        scroll.pack(side=tk.RIGHT, fill=tk.Y)
        self.output.pack(fill=tk.BOTH, expand=True)
        return frame

    def log(self, text: str) -> None:
        self.jobs.lines.put(text)

    def drain(self) -> None:
        chunk: list[str] = []
        try:
            while len(chunk) < 2000:
                chunk.append(self.jobs.lines.get_nowait())
        except queue.Empty:
            pass
        if chunk:
            at_end = self.output.yview()[1] >= 0.999  # pyright: ignore[reportUnknownMemberType]
            self.output.insert(tk.END, "".join(chunk))
            # Keep the pane bounded.
            lines = int(self.output.index("end-1c").split(".")[0])
            if lines > 20000:
                self.output.delete("1.0", f"{lines - 20000}.0")
            if at_end:
                self.output.see(tk.END)
        n = self.jobs.count()
        self.v_status.set(f"{n} running" if n else "ready")
        self.win.after(100, self.drain)

    def copy(self, text: str) -> None:
        self.win.clipboard_clear()
        self.win.clipboard_append(text)
        self.log("copied to the clipboard\n")

    def close(self) -> None:
        self.save()
        self.win.destroy()

    def run(self) -> None:
        self.win.mainloop()


def main(root_dir: Path, project_dir: Path) -> int:
    LauncherApp(root_dir, project_dir).run()
    return 0
