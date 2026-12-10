// The cancel of a running sign-in (ACC-06): the device-code dialog's Cancel
// and Escape, and the account wizard closed while its sign-in runs, only mark
// the sign-in `cancelling`; this, mounted with the shell whether or not a
// dialog shows, sends `operation_cancel` once the sign-in's id is known, at
// most once per id. The dialogs mount only while shown (shell/lazy.tsx), so
// the send cannot live in one of them.

import { useEffect, useRef } from "react";
import { cancelSignIn } from "@/app/signin";
import { useAppSelector, useDispatch } from "@/app/store";

export function SignInCancel() {
  const dispatch = useDispatch();
  const operationId = useAppSelector((s) => s.signIn?.operation_id ?? null);
  const cancelling = useAppSelector((s) => s.signIn?.cancelling ?? false);
  const sentFor = useRef<string | null>(null);
  useEffect(() => {
    if (!cancelling || !operationId || sentFor.current === operationId) return;
    sentFor.current = operationId;
    void cancelSignIn(dispatch, operationId);
  }, [cancelling, operationId, dispatch]);
  return null;
}
