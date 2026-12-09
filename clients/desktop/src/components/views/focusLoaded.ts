import { useCallback } from "react";
import { useAppState, useDispatch } from "@/app/store";

/**
 * For a view that loaded after the focus was asked of it: the focus the
 * model holds moves into the pane now there, unless it went elsewhere.
 */
export function useFocusLoaded(): () => void {
  const s = useAppState();
  const dispatch = useDispatch();
  const pane = s.focus;
  return useCallback(() => {
    if (document.activeElement === null || document.activeElement === document.body) dispatch({ type: "focus", pane });
  }, [dispatch, pane]);
}
