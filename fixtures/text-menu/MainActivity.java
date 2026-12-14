package org.pengudroid.textmenuprobe;

import android.app.Activity;
import android.os.Bundle;
import android.text.Editable;
import android.text.TextWatcher;
import android.view.ActionMode;
import android.view.Menu;
import android.view.MenuItem;
import android.view.MotionEvent;
import android.view.textclassifier.TextClassifier;
import android.util.Log;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.TextView;

/** Side-by-side controls for native and deliberately absent selection toolbars. */
public final class MainActivity extends Activity {
    private static final String ORIGINAL = "Penguin selects text";

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        LinearLayout content = new LinearLayout(this);
        content.setOrientation(LinearLayout.VERTICAL);
        content.setPadding(dp(20), dp(44), dp(20), 0);
        addEditor(content, "Native selection toolbar", false);
        addEditor(content, "Qt fallback (Android toolbar disabled)", true);
        content.setFocusableInTouchMode(true);
        setContentView(content);
        content.requestFocus();
    }

    private void addEditor(LinearLayout content, String label, boolean fallback) {
        TextView title = new TextView(this);
        title.setText(label);
        content.addView(title);
        EditText editor = new EditText(this);
        editor.setSingleLine(true);
        editor.setText(ORIGINAL);
        editor.setTextSize(20);
        editor.setTextClassifier(TextClassifier.NO_OP);
        content.addView(editor, new LinearLayout.LayoutParams(-1, dp(64)));
        if (!fallback) return;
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
    }

    private int dp(int value) {
        return Math.round(value * getResources().getDisplayMetrics().density);
    }
}
