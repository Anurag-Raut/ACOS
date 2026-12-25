package com.android.webview.chromium;

import android.view.KeyEvent;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/** Android key events as DOM keys. */
final class AcosKeys {
    private AcosKeys() {}

    /** The `input.key` request for an event, or null for a key the page does not get. */
    static JSONObject request(KeyEvent event, boolean down) throws JSONException {
        String key = named(event.getKeyCode());
        String text = null;
        if (key == null) {
            if (event.isSystem()) {
                return null;
            }
            int unicode = event.getUnicodeChar();
            if (unicode < 0x20 || (unicode & android.view.KeyCharacterMap.COMBINING_ACCENT) != 0) {
                return null;
            }
            key = new String(Character.toChars(unicode));
            text = event.isCtrlPressed() || event.isAltPressed() || event.isMetaPressed() ? null : key;
        }
        JSONArray modifiers = new JSONArray();
        if (event.isAltPressed()) {
            modifiers.put("alt");
        }
        if (event.isCtrlPressed()) {
            modifiers.put("ctrl");
        }
        if (event.isMetaPressed()) {
            modifiers.put("meta");
        }
        if (event.isShiftPressed()) {
            modifiers.put("shift");
        }
        JSONObject request = new JSONObject()
                .put("action", down ? "down" : "up")
                .put("key", key)
                .put("code", codeOf(event.getKeyCode(), key))
                .put("modifiers", modifiers);
        if (down && text != null) {
            request.put("text", text);
        }
        return request;
    }

    private static String named(int keyCode) {
        switch (keyCode) {
            case KeyEvent.KEYCODE_ENTER:
            case KeyEvent.KEYCODE_NUMPAD_ENTER:
            case KeyEvent.KEYCODE_DPAD_CENTER:
                return "Enter";
            case KeyEvent.KEYCODE_TAB:
                return "Tab";
            case KeyEvent.KEYCODE_DEL:
                return "Backspace";
            case KeyEvent.KEYCODE_FORWARD_DEL:
                return "Delete";
            case KeyEvent.KEYCODE_ESCAPE:
                return "Escape";
            case KeyEvent.KEYCODE_DPAD_LEFT:
                return "ArrowLeft";
            case KeyEvent.KEYCODE_DPAD_UP:
                return "ArrowUp";
            case KeyEvent.KEYCODE_DPAD_RIGHT:
                return "ArrowRight";
            case KeyEvent.KEYCODE_DPAD_DOWN:
                return "ArrowDown";
            case KeyEvent.KEYCODE_MOVE_HOME:
                return "Home";
            case KeyEvent.KEYCODE_MOVE_END:
                return "End";
            case KeyEvent.KEYCODE_PAGE_UP:
                return "PageUp";
            case KeyEvent.KEYCODE_PAGE_DOWN:
                return "PageDown";
            default:
                return null;
        }
    }

    private static String codeOf(int keyCode, String key) {
        if (keyCode >= KeyEvent.KEYCODE_A && keyCode <= KeyEvent.KEYCODE_Z) {
            return "Key" + (char) ('A' + keyCode - KeyEvent.KEYCODE_A);
        }
        if (keyCode >= KeyEvent.KEYCODE_0 && keyCode <= KeyEvent.KEYCODE_9) {
            return "Digit" + (keyCode - KeyEvent.KEYCODE_0);
        }
        return keyCode == KeyEvent.KEYCODE_SPACE ? "Space" : key.length() > 1 ? key : "";
    }
}
