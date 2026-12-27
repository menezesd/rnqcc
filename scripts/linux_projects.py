#!/usr/bin/env python3
"""Build and check pinned Linux projects in a disposable AArch64 Linux workspace.

Use linux_sources.py --projects for the source trees. See docs/linux-projects.md
for packages and the precise scope of each test. Keep build and test logs on
failure. Never substitute a reference object for a failed C translation unit.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import shlex
import shutil
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor

SCRIPTS = Path(__file__).resolve().parent
FIXTURE = SCRIPTS.parent / "tests/fixtures/linux_projects"
CC = SCRIPTS / "linux_project_cc.sh"


def audit(log, target, expected):
    compiled = {}
    for row in log.read_text().splitlines():
        arch, src, out = row.split("\t")
        if target != arch:
            raise ValueError(f"unexpected target {arch} for {out}")
        compiled[Path(out).resolve()] = Path(src).resolve()
    if not expected:
        raise ValueError(f"no C objects found for {log}")
    rows = ["target\tsource\toutput\tsha256"]
    for path, source in sorted(expected.items()):
        actual = compiled.get(path)
        if not actual or (source and actual != source):
            raise ValueError(f"missing matching rnqcc command for {path} ({source})")
        data = path.read_bytes()
        if data[:4] != b"\x7fELF" or int.from_bytes(data[18:20], "little") != {
            "aarch64-linux": 183, "i386-linux": 3
        }[target]:
            raise ValueError(f"wrong ELF machine for {path}")
        rows.append(f"{target}\t{actual}\t{path}\t{hashlib.sha256(data).hexdigest()}")
    log.with_name("objects.tsv").write_text("\n".join(rows) + "\n")
    print(f"Verified {len(expected)} rnqcc objects in {log.parent}", flush=True)


def meson_objects(build):
    """Match built outputs, excluding configure probes and unbuilt targets."""
    objects = {}
    for item in json.loads((build / "compile_commands.json").read_text()):
        if not item["file"].endswith(".c"):
            continue
        args = shlex.split(item["command"]) if "command" in item else item["arguments"]
        if "-c" not in args or "-o" not in args:
            continue
        directory = Path(item["directory"])
        obj = (directory / args[args.index("-o") + 1]).resolve()
        if obj.is_file():
            objects[obj] = (directory / item["file"]).resolve()
    return objects


class Project:
    def __init__(self, args, name):
        self.args = args
        self.work = args.work / name
        self.work.mkdir(parents=True)
        self.log = self.work / "rnqcc.tsv"
        self.host = os.environ.copy()
        self.host.update(CC=str(CC), CXX="clang++")
        for key in ("RNQCC_LINUX_CC", "RNQCC_LINUX_CC_LOG"):
            self.host.pop(key, None)
        self.env = dict(self.host, RNQCC_LINUX_CC="aarch64-linux",
                        RNQCC_LINUX_CC_LOG=str(self.log), RNQCC_PROJECT_CC=str(args.rnqcc))
        self.src = args.source
        self.jobs = f"-j{args.jobs}"

    def run(self, *cmd, cwd=None, host=False, env=None, timeout=None):
        print("+", shlex.join(map(str, cmd)), flush=True)
        return subprocess.run(cmd, cwd=cwd or self.work, check=True,
                              env=env or (self.host if host else self.env), timeout=timeout)

    def tls(self):
        self.run("clang", FIXTURE / "tls-loader.c", "-pthread", "-ldl", "-o", "loader")
        expected = {}
        for opt in ("-O0", "-O2"):
            obj = self.work / f"tls{opt}.o"
            self.run(self.args.rnqcc, opt, "-fPIC", "-c", FIXTURE / "tls-module.c", "-o", obj)
            self.run("clang", "-shared", "-Wl,-z,defs", obj, "-o", "libtls.so")
            self.run("./loader", "./libtls.so", timeout=30)
            expected[obj] = FIXTURE / "tls-module.c"
        audit(self.log, "aarch64-linux", expected)

    def doom(self):
        # Object-only, no link, engine execution or external assets.
        source, = self.src.glob("DOOM-*/linuxdoom-1.10")
        (self.work / "errnos.h").write_text("#include <errno.h>\n")
        expected = {self.work / (p.stem + ".o"): p for p in source.glob("*.c")}

        def compile_object(pair):
            obj, src = pair
            self.run(self.args.rnqcc, "-std=gnu89", "-DNORMALUNIX", "-DLINUX", "-m32",
                     "--sysroot=/usr/i686-linux-gnu", "-I", self.work,
                     "-isystem", "/usr/i686-linux-gnu/include", "-idirafter", "/usr/include",
                     "-O2", "-c", src, "-o", obj, cwd=source,
                     env=dict(self.env, RNQCC_LINUX_CC="x86_64-linux"))

        with ThreadPoolExecutor(self.args.jobs) as pool:
            list(pool.map(compile_object, expected.items()))
        audit(self.log, "i386-linux", expected)

    def meson(self, name, *options):
        build = self.work / "build"
        self.run("meson", "setup", build, self.src / name, "--buildtype=release",
                 "-Db_pie=true", *options, host=True)
        self.run("ninja", "-C", build, self.jobs)
        return build

    def systemd(self):
        # Pin the filesystem list used by systemd 255's generated checks.
        api = self.work / "uapi/linux"
        api.mkdir(parents=True)
        shutil.copyfile(self.args.linux / "include/uapi/linux/magic.h", api / "magic.h")
        build = self.meson("systemd-255", "-Dman=disabled", "-Dhtml=disabled",
                           "-Defi=false", "-Dbootloader=disabled", "-Dtests=true",
                           "-Dmode=release", "-Ddbus=disabled", "-Dtranslations=false",
                           "-Ddefault-hierarchy=unified", f"-Dc_args=-I{api.parent} -fPIC")
        audit(self.log, "aarch64-linux", meson_objects(build))
        for tool in ("systemd", "systemctl"):
            self.run(build / tool, "--version")
        tests = (FIXTURE / "systemd-tests.txt").read_text().splitlines()
        for test in tests:
            if test == "test-bus-marshal":
                self.run("dbus-run-session", "--", "sh", "-c",
                         'DBUS_SYSTEM_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS" ./test-bus-marshal',
                         cwd=build, timeout=30)
            else:
                self.run(build / test, cwd=build, timeout=30)
        print(f"Passed {len(tests)} upstream systemd tests", flush=True)

    def mesa(self):
        build = self.meson("mesa-26.1.4", "-Dplatforms=", "-Dgallium-drivers=softpipe",
                           "-Dvulkan-drivers=", "-Dllvm=disabled", "-Dglx=disabled",
                           "-Degl=enabled", "-Dgbm=disabled", "-Dgles1=disabled",
                           "-Dgles2=enabled", "-Dbuild-tests=true", "-Dvideo-codecs=")
        # meson test builds extra executables excluded from the default goal.
        try:
            self.run("meson", "test", "-C", build, "--num-processes", str(self.args.jobs),
                     "--timeout-multiplier", "4", "--print-errorlogs")
        finally:
            audit(self.log, "aarch64-linux", meson_objects(build))
        self.render(build)

    def render(self, build):
        libraries = [build / "src" / path
                     for path in ("egl", "mesa/glapi/es2api", "gallium/targets/dri")]
        env = dict(self.host, LD_LIBRARY_PATH=os.pathsep.join(map(str, libraries)),
                   LIBGL_ALWAYS_SOFTWARE="1", GALLIUM_DRIVER="softpipe",
                   EGL_PLATFORM="surfaceless", MESA_SHADER_CACHE_DISABLE="true")
        self.run(self.args.rnqcc, "-O2", "-fPIC", "-I", self.src / "mesa-26.1.4/include",
                 "-c", FIXTURE / "softpipe.c", "-o", "softpipe.o")
        self.run("clang", "softpipe.o", *[f"-L{lib}" for lib in libraries],
                 "-lEGL", "-lGLESv2", "-o", "softpipe", env=env)
        libs = subprocess.check_output(["ldd", "./softpipe"], cwd=self.work, env=env, text=True)
        for directory in libraries:
            if f"=> {directory}/" not in libs:
                raise RuntimeError(f"expected Mesa dependency from {directory}\n{libs}")
        self.run("./softpipe", env=env, timeout=30)

    def gcc(self):
        # GCC 4.7.4 still builds the C front end as C. Its config.guess and
        # config.sub predate the AArch64 host. Replace these in a private copy.
        src = self.work / "gcc-4.7.4"
        shutil.copytree(self.src / src.name, src, symlinks=True)
        for name in ("config.sub", "config.guess"):
            shutil.copy2(Path("/usr/share/misc") / name, src / name)
        build = self.work / "build"
        build.mkdir()
        base = ("-std=gnu89 -fcommon -Wno-error=incompatible-pointer-types "
                "-Wno-error=implicit-function-declaration")
        host = dict(self.host, CC="gcc", CXX="g++", CFLAGS="-O1 " + base)
        self.run(src / "configure", "--target=x86_64-linux-gnu", "--enable-languages=c",
                 "--disable-bootstrap", "--disable-werror", "--disable-multilib",
                 "--disable-libquadmath", "--disable-libsanitizer", "--disable-nls",
                 "--disable-libgomp", "--without-isl", "--disable-libssp", "--without-ppl",
                 "--without-cloog", "--disable-libatomic", cwd=build, env=host)
        self.run("make", self.jobs, "all-gcc", cwd=build, env=host)
        gcc = build / "gcc"
        ref = self.work / "reference-cc1"
        shutil.copy2(gcc / "cc1", ref)
        extra = self.work / "frontend.mk"
        extra.write_text(".PHONY: rnq-front\nrnq-front:\n\t@echo $(C_OBJS)\n")
        files = subprocess.check_output(
            ["make", "-s", "-f", "Makefile", "-f", extra, "rnq-front"],
            cwd=gcc, env=host, text=True,
        ).split()
        if "c-parser.o" not in files or "c-typeck.o" not in files:
            raise ValueError("incomplete GCC C_OBJS list")
        expected = {}
        for item in files:
            obj = (gcc / item).resolve(strict=True)
            if not obj.is_relative_to(gcc) or obj.suffix != ".o":
                raise ValueError(f"unexpected C_OBJS entry {item}")
            expected[obj] = None
            obj.unlink()
        self.run("make", self.jobs, "cc1", f"CC={CC}", f"CFLAGS=-O2 -fPIC {base}", cwd=gcc)
        audit(self.log, "aarch64-linux", expected)
        self.run(sys.executable, SCRIPTS / "gcc_frontend_oracle.py", ref, gcc / "cc1",
                 src / "gcc/testsuite/gcc.c-torture/execute", self.jobs,
                 "-I", gcc / "include", "-I", gcc / "include-fixed",
                 "-I", "/usr/x86_64-linux-gnu/include", "--irix-compat", "--require-all")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="directory of pinned source trees")
    parser.add_argument("work", type=Path, help="fresh build directory")
    parser.add_argument("--linux", type=Path, help="Linux 6.6.1 source for systemd UAPI")
    parser.add_argument("--rnqcc", type=Path, default=SCRIPTS.parent / "target/release/rnqcc")
    parser.add_argument("-j", "--jobs", type=int, default=4)
    names = ["tls", "doom", "gcc", "systemd", "mesa"]
    parser.add_argument("--project", action="append", choices=names)
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("jobs must be positive")
    if platform.system() != "Linux" or platform.machine() != "aarch64":
        parser.error("these build and runtime tests use an AArch64 Linux host")
    args.source = args.source.resolve(strict=True)
    args.work = args.work.resolve()
    args.rnqcc = args.rnqcc.resolve(strict=True)
    args.linux = (args.linux or args.source / "linux-6.6.1").resolve()
    for name in args.project or names:
        project = Project(args, name)
        getattr(project, name)()


if __name__ == "__main__":
    main()

