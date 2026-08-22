"""Global paths and environment setup for the transcriber backend."""
import os
import sys
import subprocess as _subprocess


def _hide_child_console_windows():
    """让子进程（netstat/taskkill/ffmpeg/yt-dlp 等）在 pythonw 环境下不闪黑窗。

    父进程是 pythonw.exe（无控制台）。默认情况下 spawn 控制台子程序时，
    Windows 会为它新开一个黑色控制台窗口，造成启动/处理时黑窗闪烁。

    注意：subprocess.Popen 是「类」而非函数——asyncio.windows_utils 会写
    `class Popen(subprocess.Popen)` 继承它。若把它替换成普通函数，asyncio
    导入时立刻抛 TypeError（即此前「无法连接」的根因）。因此这里用子类
    保留「类」的身份。只替换 Popen 即可同时覆盖 subprocess.run（其内部
    同样走 Popen），覆盖 netstat/taskkill/ffmpeg/yt-dlp 全部调用点。
    """
    if os.name != "nt":
        return
    CREATE_NO_WINDOW = 0x08000000

    _Popen = _subprocess.Popen

    class Popen(_Popen):
        def __init__(self, *args, **kwargs):
            kwargs["creationflags"] = kwargs.get("creationflags", 0) | CREATE_NO_WINDOW
            super().__init__(*args, **kwargs)

    _subprocess.Popen = Popen


_hide_child_console_windows()

# --- 是否 PyInstaller 打包（frozen）---
IS_FROZEN = getattr(sys, "frozen", False)

# --- Resolve the Python that hosts us to locate its site-packages ---
# 开源可移植:优先 VIDEOLENS_TOOLS 环境变量,其次探测常见便携 Python 布局,
# 都找不到时退回当前解释器目录(标准 import 机制会自己解析 site-packages)。
PROJECT_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PYTHON_DIR = os.path.dirname(sys.executable)
_TOOLS_OVERRIDE = os.environ.get("VIDEOLENS_TOOLS") or ""
_TOOLS_CANDIDATES = [
    _TOOLS_OVERRIDE,
    r"D:\python123\tools",  # 本机开发环境(nuget python)
    os.path.dirname(PYTHON_DIR),  # python.exe 上级目录(常见便携布局)
]
TOOLS = next((p for p in _TOOLS_CANDIDATES if p and os.path.isdir(p)), None)
SITE = os.path.join(TOOLS, "Lib", "site-packages") if TOOLS else None

# --- CUDA runtime DLL dirs（开发环境，ctranslate2 需要）---
NVIDIA_DIRS = (
    [
        os.path.join(SITE, "nvidia", "cublas", "bin"),
        os.path.join(SITE, "nvidia", "cuda_runtime", "bin"),
        os.path.join(SITE, "nvidia", "cudnn", "bin"),
        os.path.join(SITE, "ctranslate2"),
    ]
    if SITE
    else []
)

def add_dll_dirs():
    if IS_FROZEN:
        # PyInstaller 打包：DLL 被散落在 _internal 的「包布局」子目录里
        # （nvidia/cublas/bin、nvidia/cuda_runtime/bin、nvidia/cudnn/bin、
        #   ctranslate2、av.libs、numpy.libs …）。只把根目录加入搜索路径不够——
        #   ctranslate2 的 __init__ 只 add 自己所在目录，而 cublas64_12.dll /
        #   cudart64_12.dll 在 nvidia/*/bin 下，WhisperModel(device="cuda")
        #   会因找不到 cublas 而加载失败。这里递归把含 .dll/.pyd 的目录
        #   全部加入 DLL 搜索路径（本函数在 import ctranslate2 之前被调用）。
        root = getattr(sys, "_MEIPASS", None)
        if root and hasattr(os, "add_dll_directory"):
            dll_dirs = []
            for dirpath, _dirnames, filenames in os.walk(root):
                if any(f.lower().endswith((".dll", ".pyd")) for f in filenames):
                    dll_dirs.append(dirpath)
            for d in dll_dirs:
                try:
                    os.add_dll_directory(d)
                except OSError:
                    pass
            os.environ["PATH"] = os.environ.get("PATH", "") + ";" + ";".join(dll_dirs)
        return
    if hasattr(os, "add_dll_directory"):
        for d in NVIDIA_DIRS:
            try:
                os.add_dll_directory(d)
            except OSError:
                pass
    os.environ["PATH"] = os.environ.get("PATH", "") + ";" + ";".join(NVIDIA_DIRS)

# --- 用户数据目录（打包版写到这里，可被环境变量覆盖）---
# 与 Rust 壳 data_dir() 保持一致：本机 explorer 启动的进程对 %LOCALAPPDATA% 的读写可能
# 被安全软件文件隔离（导致历史读空/缓存不落盘），D:\ 不受影响，故优先放 D:\VideoLens。
def _user_data_dir():
    override = os.environ.get("VIDEOLENS_DATA_DIR")
    if override and override.strip():
        return override.strip()
    if os.path.isdir("D:\\"):
        return os.path.join("D:\\", "VideoLens")
    base = os.environ.get("LOCALAPPDATA") or os.environ.get("APPDATA") or os.path.expanduser("~")
    return os.path.join(base, "VideoLens")

# --- Model ---
# 优先级：MODEL_DIR 环境变量 > 打包默认(用户数据目录) > 开发机已有模型/项目 models 目录
def _dev_model_dir():
    """开发环境模型目录:优先已存在的本机模型,否则落到 <项目>/models。"""
    local = r"D:\python123\models\faster-whisper-large-v3"
    if os.path.isdir(local):
        return local
    return os.path.join(PROJECT_ROOT, "models", "faster-whisper-large-v3")

MODEL_DIR = os.environ.get("MODEL_DIR") or (
    os.path.join(_user_data_dir(), "models", "faster-whisper-large-v3")
    if IS_FROZEN else _dev_model_dir()
)

def resolve_model_dir():
    if os.path.isdir(MODEL_DIR) and os.path.isfile(os.path.join(MODEL_DIR, "model.bin")):
        return MODEL_DIR
    # fallback: 在若干候选根目录下扫描 faster-whisper-* 模型目录
    candidates = [r"D:\python123\models", os.path.join(_user_data_dir(), "models"),
                  os.path.join(PROJECT_ROOT, "models")]
    for base in candidates:
        if os.path.isdir(base):
            for name in os.listdir(base):
                if name.startswith("faster-whisper"):
                    p = os.path.join(base, name)
                    if os.path.isfile(os.path.join(p, "model.bin")):
                        return p
    return MODEL_DIR

# --- Data / workspace ---
# 优先级：VIDEOLENS_WORKSPACE 环境变量 > 打包默认(用户数据目录) > 开发机现有工作区/项目 workspace
def _dev_workspace():
    return os.path.join(PROJECT_ROOT, "workspace")

WORKSPACE = os.environ.get("VIDEOLENS_WORKSPACE") or (
    os.path.join(_user_data_dir(), "workspace")
    if IS_FROZEN else _dev_workspace()
)
FRAMES_DIR = os.path.join(WORKSPACE, "frames")
os.makedirs(WORKSPACE, exist_ok=True)
os.makedirs(FRAMES_DIR, exist_ok=True)

# --- 封面本地缓存（/api/resolve 时下载，卡片墙用本地图，失败渐变兜底）---
COVERS_DIR = os.path.join(WORKSPACE, "covers")
os.makedirs(COVERS_DIR, exist_ok=True)

# --- ffmpeg (imageio-ffmpeg ships a static binary) ---
try:
    import imageio_ffmpeg
    FFMPEG = imageio_ffmpeg.get_ffmpeg_exe()
except Exception:
    FFMPEG = "ffmpeg"
