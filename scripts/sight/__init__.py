"""Modular Ghosthand Sight package: filters, detectors, fusion, hand control, uinput, and IPC."""
from .detectors import MediaPipeTasksSightDetector, OpenCvSightDetector, RawSightObservation
from .filters import GazeCalibrator, OneEuroFilter1D, OneEuroFilter2D
from .fusion import SightFusionEngine, SightState
from .hand_calibrator import HandCalibrator
from .hand_control import HandTrackpadController
from .ipc import (
    DEFAULT_AUX_CALIBRATION_PATH,
    DEFAULT_CALIBRATION_PATH,
    DEFAULT_CAMERA,
    DEFAULT_GHOSTHAND_URL,
    DEFAULT_HAND_CALIBRATION_PATH,
    DEFAULT_MODEL_DIR,
    DEFAULT_PORT,
    HAND_STATE_NAMES,
    SHM_HOLOGRAM_RECT_FMT,
    SHM_HOLOGRAM_RECT_PATH,
    SHM_HOLOGRAM_RECT_SIZE,
    SHM_POINTER_FMT,
    SHM_POINTER_PATH,
    SHM_POINTER_SIZE,
    HologramBoundsReader,
    PointerPusher,
    ShmPointerPublisher,
    detect_screen_geometry,
    resolve_graphical_env,
    unlock_v4l2_fps,
)
from .ir_gaze import BrioIrGazeTracker, IrGazeSample, extract_pccr_from_eye_crop
from .parallel_hand import ParallelHandWorker
from .uinput_io import (
    GnomeFocusController,
    PhysicalMouseWatcher,
    UinputAbsolutePointer,
    UinputKeyboard,
    UinputRelativeMouse,
)

__all__ = [
    "BrioIrGazeTracker",
    "DEFAULT_AUX_CALIBRATION_PATH",
    "DEFAULT_CALIBRATION_PATH",
    "DEFAULT_CAMERA",
    "DEFAULT_GHOSTHAND_URL",
    "DEFAULT_HAND_CALIBRATION_PATH",
    "DEFAULT_MODEL_DIR",
    "DEFAULT_PORT",
    "GazeCalibrator",
    "GnomeFocusController",
    "HAND_STATE_NAMES",
    "HandCalibrator",
    "HandTrackpadController",
    "HologramBoundsReader",
    "IrGazeSample",
    "MediaPipeTasksSightDetector",
    "OneEuroFilter1D",
    "OneEuroFilter2D",
    "OpenCvSightDetector",
    "ParallelHandWorker",
    "PhysicalMouseWatcher",
    "PointerPusher",
    "RawSightObservation",
    "SHM_HOLOGRAM_RECT_FMT",
    "SHM_HOLOGRAM_RECT_PATH",
    "SHM_HOLOGRAM_RECT_SIZE",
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
    "extract_pccr_from_eye_crop",
    "resolve_graphical_env",
    "unlock_v4l2_fps",
]
