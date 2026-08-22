# -*- mode: python ; coding: utf-8 -*-
"""PyInstaller spec: bundle the FastAPI backend as backend.exe (onedir)."""
import os
from PyInstaller.utils.hooks import collect_all, collect_dynamic_libs

# 项目根 = spec 所在目录的上级(开源可移植,不写死机器路径)。
# SPECPATH 在不同 PyInstaller 版本/调用方式下可能是「目录」或「spec 文件全路径」,
# 统一归一化为 spec 所在目录再取上级;不能直接用 dirname 两次(会多减一层)。
SPEC_DIR = os.path.abspath(SPECPATH) if os.path.isdir(SPECPATH) else os.path.dirname(os.path.abspath(SPECPATH))
PROJECT_ROOT = os.path.dirname(SPEC_DIR)

datas = []
binaries = []
hiddenimports = []

# 重依赖：整包收集（datas + binaries + hiddenimports），确保 c 扩展/数据文件不缺
HEAVY = [
    'faster_whisper', 'ctranslate2', 'librosa', 'yt_dlp', 'sklearn', 'scipy',
    'numpy', 'uvicorn', 'fastapi', 'pydantic', 'imageio_ffmpeg', 'tokenizers',
    'huggingface_hub', 'av', 'soundfile', 'soxr', 'audioread',
    'pooch', 'lazy_loader', 'joblib', 'threadpoolctl',
    'fpdf',
]
for p in HEAVY:
    try:
        d, b, h = collect_all(p)
        datas += d
        binaries += b
        hiddenimports += h
    except Exception as e:
        print(f"[spec] collect_all({p}) failed: {e}")

# CUDA 动态库（ctranslate2 GPU 需要）
for nv in ['nvidia.cublas', 'nvidia.cudnn', 'nvidia.cuda_runtime',
           'nvidia.cusolver', 'nvidia.cusparse']:
    try:
        binaries += collect_dynamic_libs(nv)
    except Exception as e:
        print(f"[spec] cuda {nv}: {e}")

# uvicorn 动态 worker/协议导入 + 后端模块
hiddenimports += [
    'uvicorn.logging', 'uvicorn.loops', 'uvicorn.loops.auto',
    'uvicorn.protocols', 'uvicorn.protocols.http', 'uvicorn.protocols.http.auto',
    'uvicorn.protocols.http.h11_impl', 'uvicorn.protocols.websockets',
    'uvicorn.protocols.websockets.auto', 'uvicorn.lifespan', 'uvicorn.lifespan.on',
    'asyncio', 'anyio',
    'backend', 'backend.app', 'backend.config', 'backend.transcriber',
    'backend.downloader', 'backend.cleaner', 'backend.markdown_builder',
    'backend.bilibili_api', 'backend.pdf_export', 'backend.nodetools',
]

a = Analysis(
    ['backend_entry.py'],
    pathex=[PROJECT_ROOT],
    binaries=binaries,
    datas=datas,
    hiddenimports=hiddenimports,
    hookspath=[],
    hooksconfig={},
    runtime_hooks=[],
    excludes=[],
    noarchive=False,
)

pyz = PYZ(a.pure)

exe = EXE(
    pyz,
    a.scripts,
    [],
    exclude_binaries=True,
    name='backend',
    debug=False,
    bootloader_ignore_signals=False,
    strip=False,
    upx=False,
    console=False,          # 无控制台窗口
    disable_windowed_traceback=False,
)

coll = COLLECT(
    exe,
    a.binaries,
    a.datas,
    strip=False,
    upx=False,
    name='backend',
)
