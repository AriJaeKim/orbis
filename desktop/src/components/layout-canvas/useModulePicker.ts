// Open/close, filter and focus state for the Add Module popover.

import { useEffect, useRef, useState } from "react";
import type { LayoutModuleCategory } from "./layoutCanvasState";

export function useModulePicker() {
  const [pickerOpen, setPickerOpen] = useState<boolean>(false);
  const [insertSlotIndex, setInsertSlotIndex] = useState<number | null>(null);
  const [searchQuery, setSearchQuery] = useState<string>("");
  const [selectedCategory, setSelectedCategory] = useState<LayoutModuleCategory | "all">("all");

  const pickerRef = useRef<HTMLDivElement | null>(null);
  const pickerSearchRef = useRef<HTMLInputElement | null>(null);
  const pickerInvokerRef = useRef<HTMLButtonElement | null>(null);
  const addElementRef = useRef<HTMLButtonElement | null>(null);

  const closePicker = () => {
    setPickerOpen(false);
    setInsertSlotIndex(null);
  };

  // Move focus after the picker mounts or unmounts so keyboard users keep their place.
  // eslint-disable-next-line no-restricted-syntax -- Moves DOM focus and subscribes to document dismiss events.
  useEffect(() => {
    if (!pickerOpen) {
      const invoker = pickerInvokerRef.current;
      pickerInvokerRef.current = null;
      if (invoker) {
        (invoker.isConnected ? invoker : addElementRef.current)?.focus();
      }
      return undefined;
    }
    pickerSearchRef.current?.focus();
    if (typeof document === "undefined") return undefined;
    const onKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape") {
        closePicker();
      }
    };
    const onMouseDown = (event: MouseEvent) => {
      if (pickerRef.current && !pickerRef.current.contains(event.target as Node)) {
        closePicker();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    document.addEventListener("mousedown", onMouseDown);
    return () => {
      document.removeEventListener("keydown", onKeyDown);
      document.removeEventListener("mousedown", onMouseDown);
    };
  }, [pickerOpen]);

  const handleOpenPickerAt = (slotIndex: number | null, invoker: HTMLButtonElement) => {
    pickerInvokerRef.current = invoker;
    setInsertSlotIndex(slotIndex);
    setSearchQuery("");
    setSelectedCategory("all");
    setPickerOpen(true);
  };

  return {
    pickerOpen,
    insertSlotIndex,
    searchQuery,
    setSearchQuery,
    selectedCategory,
    setSelectedCategory,
    pickerRef,
    pickerSearchRef,
    addElementRef,
    closePicker,
    handleOpenPickerAt,
  };
}

export type ModulePickerState = ReturnType<typeof useModulePicker>;
