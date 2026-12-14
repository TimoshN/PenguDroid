package org.pengudroid.textmenuprobe;

import android.app.Activity;
import android.content.ClipData;
import android.content.ClipDescription;
import android.content.ClipboardManager;
import android.graphics.Color;
import android.graphics.drawable.ColorDrawable;
import android.os.Bundle;
import android.text.Editable;
import android.text.TextWatcher;
import android.view.ActionMode;
import android.view.Gravity;
import android.view.Menu;
import android.view.MenuItem;
import android.view.MotionEvent;
import android.view.textclassifier.TextClassifier;
import android.util.Log;
import android.widget.Button;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.PopupWindow;
import android.widget.TextView;

/** Side-by-side controls for native and deliberately absent selection toolbars. */
public final class MainActivity extends Activity {
    private static final String ORIGINAL = "Penguin selects text";

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        LinearLayout content = new LinearLayout(this);
        content.setOrientation(LinearLayout.VERTICAL);
        content.setPadding(dp(20), dp(44), dp(20), 0);
        EditText nativeEditor = addEditor(content, "Native selection toolbar", false);
        addEditor(content, "Qt fallback (Android toolbar disabled)", true);
        Button popup = new Button(this);
        popup.setText("Open non-focusable toolbar");
        popup.setOnClickListener(v -> showToolbar(content));
        content.addView(popup);
        Button copy = new Button(this);
        copy.setText("Test Android copy and paste");
        copy.setOnClickListener(v -> testClipboard(nativeEditor));
        content.addView(copy);
        content.setFocusableInTouchMode(true);
        setContentView(content);
        content.requestFocus();
    }

    private EditText addEditor(LinearLayout content, String label, boolean fallback) {
        TextView title = new TextView(this);
        title.setText(label);
        content.addView(title);
        EditText editor = new EditText(this) {
            @Override protected void onSelectionChanged(int start, int end) {
                super.onSelectionChanged(start, end);
                if (!fallback) Log.i("TextMenuProbe", "native selection=" + start + ":" + end);
            }
        };
        editor.setSingleLine(true);
        editor.setText(ORIGINAL);
        editor.setTextSize(20);
        editor.setTextClassifier(TextClassifier.NO_OP);
        content.addView(editor, new LinearLayout.LayoutParams(-1, dp(64)));
        if (!fallback) {
            editor.setCustomSelectionActionModeCallback(new ActionMode.Callback() {
                @Override public boolean onCreateActionMode(ActionMode mode, Menu menu) { return true; }
                @Override public boolean onPrepareActionMode(ActionMode mode, Menu menu) { return false; }
                @Override public boolean onActionItemClicked(ActionMode mode, MenuItem item) {
                    if (item.getItemId() == android.R.id.selectAll) {
                        Log.i("TextMenuProbe", "native Select All clicked");
                    }
                    return false;
                }
                @Override public void onDestroyActionMode(ActionMode mode) {}
            });
            return editor;
        }
        // Model a widget that selects text but does not show an ActionMode.
        ActionMode.Callback disabled = new ActionMode.Callback() {
            @Override public boolean onCreateActionMode(ActionMode mode, Menu menu) { return false; }
            @Override public boolean onPrepareActionMode(ActionMode mode, Menu menu) { return false; }
            @Override public boolean onActionItemClicked(ActionMode mode, MenuItem item) { return false; }
            @Override public void onDestroyActionMode(ActionMode mode) {}
        };
        editor.setCustomSelectionActionModeCallback(disabled);
        editor.setCustomInsertionActionModeCallback(disabled);
        editor.setShowSoftInputOnFocus(false);
        editor.setOnLongClickListener(view -> true);
        editor.setOnTouchListener((view, event) -> {
            if (event.getActionMasked() == MotionEvent.ACTION_UP
                    && event.getEventTime() - event.getDownTime() >= 500) {
                // Let EditText finish processing the gesture before setting the
                // selection that the Qt fallback will inspect after release.
                editor.post(() -> editor.setSelection(0,
                    ORIGINAL.contentEquals(editor.getText()) ? 7 : 0));
            }
            return false;
        });
        editor.addTextChangedListener(new TextWatcher() {
            @Override public void beforeTextChanged(CharSequence s, int start, int count, int after) {}
            @Override public void onTextChanged(CharSequence s, int start, int before, int count) {}
            @Override public void afterTextChanged(Editable s) {
                Log.i("TextMenuProbe", "fallback text length=" + s.length()
                    + " restored=" + ORIGINAL.contentEquals(s));
            }
        });
        return editor;
    }

    private void testClipboard(EditText editor) {
        final String sample = "Пингвин 🐧";
        try {
            ClipboardManager manager = getSystemService(ClipboardManager.class);
            String plain = "Тест plain 📋";
            manager.setPrimaryClip(ClipData.newPlainText(null, plain));
            ClipData first = manager.getPrimaryClip();
            if (first == null || !plain.contentEquals(first.getItemAt(0).getText())) {
                throw new IllegalStateException("plain clipboard roundtrip failed");
            }
            Log.i("TextMenuProbe", "plain clipboard roundtrip passed");

            editor.setText(sample);
            editor.requestFocus();
            editor.selectAll();
            if (!editor.onTextContextMenuItem(android.R.id.copy)) {
                throw new IllegalStateException("copy was not handled");
            }
            ClipDescription description = manager.getPrimaryClipDescription();
            if (description == null || !description.hasMimeType(ClipDescription.MIMETYPE_TEXT_PLAIN)) {
                throw new IllegalStateException("no plain text clipboard description");
            }
            editor.setText("");
            if (!editor.onTextContextMenuItem(android.R.id.paste) || !sample.contentEquals(editor.getText())) {
                throw new IllegalStateException("clipboard paste did not return the sample");
            }
            Log.i("TextMenuProbe", "Android copy and paste passed");
        } catch (RuntimeException error) {
            // Never log a clipboard payload, even when the test receives an unexpected value.
            Log.e("TextMenuProbe", "Android copy and paste failed: " + error.getClass().getSimpleName());
        } finally {
            editor.setText(ORIGINAL);
        }
    }

    /** A toolbar with a transparent area, like a floating selection menu. */
    private void showToolbar(LinearLayout anchor) {
        final int width = dp(220), height = dp(150), padding = dp(70);
        FrameLayout panel = new FrameLayout(this);
        Button action = new Button(this);
        action.setText("Toolbar action");
        FrameLayout.LayoutParams params = new FrameLayout.LayoutParams(width, height - padding);
        params.topMargin = padding;
        panel.addView(action, params);
        PopupWindow window = new PopupWindow(panel, width, height, false);
        window.setBackgroundDrawable(new ColorDrawable(Color.TRANSPARENT));
        window.setClippingEnabled(false);
        action.setOnClickListener(v -> {
            Log.i("TextMenuProbe", "non-focusable toolbar action clicked");
            window.dismiss();
        });
        panel.getViewTreeObserver().addOnComputeInternalInsetsListener(info -> {
            info.touchableRegion.set(0, padding, width, height);
            info.setTouchableInsets(android.view.ViewTreeObserver.InternalInsetsInfo.TOUCHABLE_INSETS_REGION);
        });
        window.showAtLocation(anchor, Gravity.TOP | Gravity.LEFT, dp(36), dp(215));
    }

    private int dp(int value) {
        return Math.round(value * getResources().getDisplayMetrics().density);
    }
}
