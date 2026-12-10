import { useCallback } from "react";
import { useAppSelector, useDispatch } from "@/app/store";

/**
 * For a view that loaded after the focus was asked of it: the focus the
 * model holds moves into the pane now there, unless it went elsewhere.
 */
export function useFocusLoaded(): () => void {
  const pane = useAppSelector((s) => s.focus, Object.is);
  const dispatch = useDispatch();
  return useCallback(() => {
    if (document.activeElement === null || document.activeElement === document.body) dispatch({ type: "focus", pane });
  }, [dispatch, pane]);
}
