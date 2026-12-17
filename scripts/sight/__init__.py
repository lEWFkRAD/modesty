"""Modular Ghosthand Sight package: filters, detectors, fusion, hand control, uinput, and IPC."""
from .detectors import MediaPipeTasksSightDetector, OpenCvSightDetector, RawSightObservation
from .filters import GazeCalibrator, OneEuroFilter1D, OneEuroFilter2D
from .fusion import SightFusionEngine, SightState
from .hand_control import HandTrackpadController
from .ipc import (
    DEFAULT_AUX_CALIBRATION_PATH,
    DEFAULT_CALIBRATION_PATH,
    DEFAULT_CAMERA,
    DEFAULT_GHOSTHAND_URL,
    DEFAULT_MODEL_DIR,
    DEFAULT_PORT,
    HAND_STATE_NAMES,
    SHM_POINTER_FMT,
    SHM_POINTER_PATH,
    SHM_POINTER_SIZE,
    PointerPusher,
    ShmPointerPublisher,
    detect_screen_geometry,
    resolve_graphical_env,
)
from .uinput_io import (
    GnomeFocusController,
    PhysicalMouseWatcher,
    UinputAbsolutePointer,
    UinputKeyboard,
    UinputRelativeMouse,
)

__all__ = [
    "DEFAULT_AUX_CALIBRATION_PATH",
    "DEFAULT_CALIBRATION_PATH",
    "DEFAULT_CAMERA",
    "DEFAULT_GHOSTHAND_URL",
    "DEFAULT_MODEL_DIR",
    "DEFAULT_PORT",
    "GazeCalibrator",
    "GnomeFocusController",
    "HAND_STATE_NAMES",
    "HandTrackpadController",
    "MediaPipeTasksSightDetector",
    "OneEuroFilter1D",
    "OneEuroFilter2D",
    "OpenCvSightDetector",
    "PhysicalMouseWatcher",
    "PointerPusher",
    "RawSightObservation",
    "SHM_POINTER_FMT",
    "SHM_POINTER_PATH",
    "SHM_POINTER_SIZE",
    "ShmPointerPublisher",
    "SightFusionEngine",
    "SightState",
    "UinputAbsolutePointer",
    "UinputKeyboard",
    "UinputRelativeMouse",
    "detect_screen_geometry",
    "resolve_graphical_env",
]
