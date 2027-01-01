"""Use PyTorch's current GPU for Nyx and its PCI address for EGL."""

import ctypes as ct
import os
import struct
from importlib import import_module
from pathlib import Path

from ..records import VIEWS
from . import nyx

_worker: tuple[int, nyx.Runtime] | None = None


def _egl(pci: str) -> int:
    # Device indices are local to the loader used by glcontext.
    loader = os.getenv("GLCONTEXT_LINUX_LIBEGL") or "libEGL.so.1"
    os.environ["GLCONTEXT_LINUX_LIBEGL"] = loader
    lib = ct.CDLL(loader)
    lib.eglGetProcAddress.restype = ct.c_void_p
    query = ct.CFUNCTYPE(
        ct.c_uint, ct.c_int, ct.POINTER(ct.c_void_p), ct.POINTER(ct.c_int)
    )(lib.eglGetProcAddress(b"eglQueryDevicesEXT"))
    string = ct.CFUNCTYPE(ct.c_char_p, ct.c_void_p, ct.c_int)(
        lib.eglGetProcAddress(b"eglQueryDeviceStringEXT")
    )
    count = ct.c_int()
    if not query(0, None, ct.byref(count)):
        message = "EGL device count failed"
        raise RuntimeError(message)
    handles = (ct.c_void_p * count.value)()
    if not query(count.value, handles, ct.byref(count)):
        message = "EGL enumeration failed"
        raise RuntimeError(message)
    for index, handle in enumerate(handles[: count.value]):
        # EGL_DRM_RENDER_NODE_FILE_EXT or EGL_DRM_DEVICE_FILE_EXT
        node = string(handle, 0x3377) or string(handle, 0x3233)
        if node:
            drm = Path("/sys/class/drm") / Path(os.fsdecode(node)).name
            if (drm / "device").resolve().name == pci:
                return index
    message = f"No EGL device for PCI address {pci}"
    raise RuntimeError(message)


def _align(identity: bytes) -> None:
    domain, bus, slot, function = struct.unpack("<4I", identity)
    pci = f"{domain:04x}:{bus:02x}:{slot:02x}.{function}"
    os.environ["GLCONTEXT_DEVICE_INDEX"] = str(_egl(pci))


def check_device(device: int) -> None:
    """Start and calibrate once, before accepting any production batch."""
    runtime(device)


def runtime(device: int) -> nyx.Runtime:
    global _worker
    nyx._main()
    if _worker is None:
        from . import calibration
        from .image import render_camera

        import_module("torch").cuda.set_device(device)
        cameras = calibration.cameras()
        native = tuple(
            render_camera(camera, scale)
            for camera, (_, _, scale) in zip(cameras, VIEWS, strict=True)
        )
        renderer = nyx.Runtime(native)
        try:
            _align(renderer.renderer.device_identity().data)
            calibration.verify(renderer, cameras, native)
        except BaseException:
            renderer.shutdown()
            raise
        _worker = (device, renderer)
    if _worker[0] != device:
        message = "Cannot switch physical devices inside a running worker"
        raise RuntimeError(message)
    return _worker[1]


def shutdown() -> None:
    """The worker exits with os._exit, bypassing Python finalizers."""
    global _worker
    if _worker is not None:
        _worker[1].shutdown()
        _worker = None
