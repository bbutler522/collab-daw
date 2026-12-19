import { createContext, useContext } from "react";
import type { AutomationOwner } from "../project/automation";

/**
 * How mixer and track controls take part in automation. Provided by the
 * app; the default (outside a provider) is plain static controls.
 */
export interface AutomationApi {
  /** The value to show: the lane's value at the playhead, or `fallback`. */
  value(owner: AutomationOwner, lane: string, fallback: number): number;
  /** Whether the lane has points (the control follows it, not its own value). */
  automated(owner: AutomationOwner, lane: string): boolean;
  /**
   * A control moved. While the lane is in Write and the song is playing,
   * this writes a point at the playhead and returns true (the control's
   * static value should stay as it is). Otherwise false.
   */
  write(owner: AutomationOwner, lane: string, value: number): boolean;
}

export const STATIC_CONTROLS: AutomationApi = {
  value: (_o, _l, fallback) => fallback,
  automated: () => false,
  write: () => false,
};

export const AutomationContext = createContext<AutomationApi>(STATIC_CONTROLS);
export const useAutomation = () => useContext(AutomationContext);
