// No production importers. Kept only for src/releaseOrbisUxFixes.test.tsx; import the modules directly.

export { DesktopLayoutCanvas } from "./DesktopLayoutCanvas";

export {
  LAYOUT_ELEMENT_DRAG_MIME,
  detachElementToGrid,
  encodeElementDragPayload,
  moveElementToContainer,
  resetDetachedElements,
  resetLayoutForPreset,
  returnElementToOrigin,
  validateLayoutCanvasState,
  type LayoutChildElement,
} from "./layoutCanvasState";
