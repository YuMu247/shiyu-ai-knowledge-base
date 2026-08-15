"""PyInstaller 入口：启动 FastAPI 后端（打包版）。

由 video-lens.exe 用 backend.exe 启动，动态端口/令牌经环境变量传入。
启动失败写 backend_err.log（与 exe 同级）。
"""
import io
import os
import sys
import traceback

# pythonw 无控制台时 stdout/stderr 为 None，uvicorn 访问 .isatty() 会崩溃
if sys.stdout is None:
    sys.stdout = io.StringIO()
if sys.stderr is None:
    sys.stderr = io.StringIO()

from backend import config  # noqa: E402
config.add_dll_dirs()

PORT = int(os.environ.get("PORT", "8000"))


def _free_port(port):
    """启动前清掉占用端口的旧后端进程（仅 Windows，异常静默跳过）。"""
    if os.name != "nt":
        return
    import subprocess
    try:
        out = subprocess.run(
            ["netstat", "-ano", "-p", "TCP"],
            capture_output=True, text=True, timeout=10,
        ).stdout
        pids = set()
        for line in out.splitlines():
            if f":{port}" not in line or "LISTENING" not in line:
                continue
            pid = line.split()[-1]
            if pid.isdigit():
                pids.add(pid)
        pids.discard(str(os.getpid()))
        for pid in pids:
            subprocess.run(
                ["taskkill", "/PID", pid, "/T", "/F"],
                capture_output=True, text=True, timeout=10,
            )
    except Exception:
        pass


def _log_path():
    if getattr(sys, "frozen", False):
        return os.path.join(os.path.dirname(sys.executable), "backend_err.log")
    return os.path.join(os.path.dirname(os.path.abspath(__file__)), "backend_err.log")


try:
    import uvicorn
    from backend.app import app  # 真实 import，让 PyInstaller 能追踪到

    _free_port(PORT)
    uvicorn.run(app, host="127.0.0.1", port=PORT, log_level="warning")
except Exception:
    try:
        with open(_log_path(), "w", encoding="utf-8") as f:
            f.write(traceback.format_exc())
    except Exception:
        pass
    raise
