"""共享的 node 定位与环境归一化工具（飞书 lark-cli / modlens 视觉引擎都要用）。

背景：GUI 启动的后端继承 explorer 的 PATH；且 Windows 进程环境块可能同时存在
"Path" 与 "PATH" 两个键（system/user 合并），CreateProcess 对大小写不敏感、
取块中先出现的那个，导致注入的 PATH 被忽略。这里统一：绝对路径定位 node，
子进程环境删除全部 PATH 变体、只保留单一 "Path" 键。
"""
import os
import subprocess


def find_node():
    """绝对路径定位 node.exe。shutil.which / where.exe 找不到时，
    扫常见目录 + 各盘根目录下的 node*/nodejs* 浅扫兜底（覆盖 D:\\node 等非常规安装路径）。"""
    import shutil as _sh
    node = _sh.which("node")
    if node and os.path.isfile(node):
        return os.path.abspath(node)
    # where.exe 兜底（System32 自带；仅在 PATH 含 node 目录时有效）
    try:
        out = subprocess.run(["where", "node"], capture_output=True, text=True,
                             timeout=10).stdout
        for line in out.splitlines():
            line = line.strip()
            if line and os.path.isfile(line):
                return os.path.abspath(line)
    except Exception:
        pass
    dirs = [
        r"D:\node",
        r"C:\Program Files\nodejs",
        r"C:\Program Files (x86)\nodejs",
        os.path.expandvars(r"%LOCALAPPDATA%\Programs\nodejs"),
        os.path.expandvars(r"%PROGRAMDATA%\nodejs"),
    ]
    for d in dirs:
        exe = os.path.join(d, "node.exe")
        if os.path.isfile(exe):
            return exe
    # 各盘根目录浅扫 node*/nodejs*
    for drive in "CDEFGH":
        root = drive + ":\\"
        if not os.path.isdir(root):
            continue
        try:
            names = os.listdir(root)
        except OSError:
            continue
        for name in names:
            low = name.lower()
            if low in ("node", "nodejs") or low.startswith(("node-", "nodejs")):
                exe = os.path.join(root, name, "node.exe")
                if os.path.isfile(exe):
                    return exe
    return None


def shell_env_with_path(*extra_dirs, strip_proxy=False):
    """子进程环境：把给定目录注入 PATH，并归一化 PATH 大小写变体
    （删掉全部 Path/PATH 键，只保留单一 "Path" 键）。

    strip_proxy=True 时移除 http_proxy/https_proxy/all_proxy：飞书是国内服务
    应直连，本机 Clash 代理未运行时走代理会 connectex 被拒；modlens(Google)
    等境外调用不剥代理。
    """
    env = {k: v for k, v in os.environ.items() if k.lower() != "path"}
    if strip_proxy:
        for k in list(env):
            if k.lower() in ("http_proxy", "https_proxy", "all_proxy"):
                del env[k]
    base = os.environ.get("PATH") or os.environ.get("Path") or ""
    dirs = [d for d in extra_dirs if d and os.path.isdir(d)]
    if dirs:
        env["Path"] = ";".join(dirs) + ";" + base
    else:
        env["Path"] = base
    return env


def npm_dir():
    return os.path.expandvars(r"%APPDATA%\npm")
