#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
export MODESTY_DESKTOP_DIR="$SCRIPT_DIR"
export GTK_IM_MODULE="${GTK_IM_MODULE:-gtk-im-context-simple}"
# WebKitGTK renders on GPU by default; the DMABUF renderer is opt-out only.
# WEBKIT_DISABLE_DMABUF_RENDERER=1 restores the old software-rendering path
# (escape hatch for historical NVIDIA repaint/input stalls on some Linux setups).
export WEBKIT_DISABLE_DMABUF_RENDERER="${WEBKIT_DISABLE_DMABUF_RENDERER:-0}"

# Pin Modesty Desktop / Widget onto the internal iGPU when present so WebKitGTK
# does not consume RTX PRO 6000 VRAM or preempt Barbatos CUDA kernels.
# Escape hatch: MODESTY_USE_DGPU=1
# Vendor is detected from /sys/class/drm/card*/device/vendor (MODESTY_DRM_DIR
# overrides that base for testing): Intel 0x8086 gets iris/intel_icd, AMD
# 0x1002 gets amdgpu + the AMD ICD if one exists. Without a detected iGPU we
# set no vendor override at all and let Mesa pick (previously everything with
# a 50_mesa.json was forced onto Intel, even on AMD iGPU hosts).
if [[ "${MODESTY_USE_DGPU:-0}" != "1" && -f /usr/share/glvnd/egl_vendor.d/50_mesa.json ]]; then
  _modesty_drm_dir="${MODESTY_DRM_DIR:-/sys/class/drm}"
  _modesty_has_intel=0
  _modesty_has_amd=0
  for _modesty_vendor_file in "$_modesty_drm_dir"/card*/device/vendor; do
    [[ -r "$_modesty_vendor_file" ]] || continue
    case "$(cat "$_modesty_vendor_file" 2>/dev/null)" in
      0x8086) _modesty_has_intel=1 ;;
      0x1002) _modesty_has_amd=1 ;;
    esac
    [[ "$_modesty_has_intel" == "1" && "$_modesty_has_amd" == "1" ]] && break
  done

  if [[ "$_modesty_has_intel" == "1" ]]; then
    export __EGL_VENDOR_LIBRARY_FILENAMES="${__EGL_VENDOR_LIBRARY_FILENAMES:-/usr/share/glvnd/egl_vendor.d/50_mesa.json}"
    export __GLX_VENDOR_LIBRARY_NAME="${__GLX_VENDOR_LIBRARY_NAME:-mesa}"
    export MESA_LOADER_DRIVER_OVERRIDE="${MESA_LOADER_DRIVER_OVERRIDE:-iris}"
    export VK_DRIVER_FILES="${VK_DRIVER_FILES:-/usr/share/vulkan/icd.d/intel_icd.json}"
    export VK_ICD_FILENAMES="${VK_ICD_FILENAMES:-/usr/share/vulkan/icd.d/intel_icd.json}"
    export DRI_PRIME="${DRI_PRIME:-0}"
  elif [[ "$_modesty_has_amd" == "1" ]]; then
    export __EGL_VENDOR_LIBRARY_FILENAMES="${__EGL_VENDOR_LIBRARY_FILENAMES:-/usr/share/glvnd/egl_vendor.d/50_mesa.json}"
    export __GLX_VENDOR_LIBRARY_NAME="${__GLX_VENDOR_LIBRARY_NAME:-mesa}"
    export MESA_LOADER_DRIVER_OVERRIDE="${MESA_LOADER_DRIVER_OVERRIDE:-amdgpu}"
    if [[ -f /usr/share/vulkan/icd.d/amd_icd.json ]]; then
      export VK_DRIVER_FILES="${VK_DRIVER_FILES:-/usr/share/vulkan/icd.d/amd_icd.json}"
      export VK_ICD_FILENAMES="${VK_ICD_FILENAMES:-/usr/share/vulkan/icd.d/amd_icd.json}"
    elif [[ -f /usr/share/vulkan/icd.d/radeon_icd.json ]]; then
      export VK_DRIVER_FILES="${VK_DRIVER_FILES:-/usr/share/vulkan/icd.d/radeon_icd.json}"
      export VK_ICD_FILENAMES="${VK_ICD_FILENAMES:-/usr/share/vulkan/icd.d/radeon_icd.json}"
    fi
    export DRI_PRIME="${DRI_PRIME:-0}"
  fi
  unset _modesty_drm_dir _modesty_has_intel _modesty_has_amd _modesty_vendor_file
fi

for cand in \
  "$SCRIPT_DIR/../target/release/modesty-desktop" \
  "$HOME/.local/bin/modesty-desktop" \
  "$SCRIPT_DIR/../target/debug/modesty-desktop" \
  "$(command -v modesty-desktop 2>/dev/null || true)"; do
  if [[ -n "$cand" && -x "$cand" ]]; then
    exec "$cand" "$@"
  fi
done

echo "[modesty-desktop] native modesty-desktop binary not found; build with: cargo build --release -p modesty-desktop" >&2
exit 1
