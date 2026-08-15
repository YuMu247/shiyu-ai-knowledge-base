"""Launch the web transcriber server on http://localhost:8000"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from backend import config  # noqa: E402

config.add_dll_dirs()

import uvicorn  # noqa: E402

if __name__ == "__main__":
    port = int(os.environ.get("PORT", "8000"))
    print(f"\n  Web 转录服务已启动，请用浏览器打开：  http://localhost:{port}\n")
    print("  （保持此窗口开启；关闭窗口即停止服务）\n")
    uvicorn.run("backend.app:app", host="127.0.0.1", port=port, log_level="warning")
