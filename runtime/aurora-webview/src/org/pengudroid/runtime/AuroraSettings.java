// SPDX-License-Identifier: Apache-2.0
package org.pengudroid.runtime;

import android.webkit.WebSettings;

/** Public WebSettings ABI. Only settings explicitly sent to Qt affect CEF;
 * unsupported preferences are local to the View, never global CEF switches. */
@SuppressWarnings("deprecation")
final class AuroraSettings extends WebSettings {
    private final Runnable changed;
    AuroraSettings(Runnable changed) { this.changed = changed; }

    private boolean mSupportZoom = true;
    private boolean mMediaPlaybackRequiresUserGesture = true;
    private boolean mBuiltInZoomControls;
    private boolean mDisplayZoomControls = true;
    private boolean mAllowFileAccess;
    private boolean mAllowContentAccess;
    private boolean mLoadWithOverviewMode;
    private boolean mEnableSmoothTransition;
    private boolean mSaveFormData;
    private boolean mSavePassword;
    private int mTextZoom = 100;
    private ZoomDensity mDefaultZoom = ZoomDensity.MEDIUM;
    private boolean mLightTouchEnabled;
    private boolean mUseWideViewPort;
    private boolean mSupportMultipleWindows;
    private LayoutAlgorithm mLayoutAlgorithm = LayoutAlgorithm.NORMAL;
    private String mStandardFontFamily = "sans-serif";
    private String mFixedFontFamily = "monospace";
    private String mSansSerifFontFamily = "sans-serif";
    private String mSerifFontFamily = "serif";
    private String mCursiveFontFamily = "cursive";
    private String mFantasyFontFamily = "fantasy";
    private int mMinimumFontSize = 8;
    private int mMinimumLogicalFontSize = 8;
    private int mDefaultFontSize = 16;
    private int mDefaultFixedFontSize = 13;
    private boolean mLoadsImagesAutomatically = true;
    private boolean mBlockNetworkImage;
    private boolean mBlockNetworkLoads;
    private boolean mDomStorageEnabled;
    private String mDatabasePath = "";
    private boolean mDatabaseEnabled;
    private boolean mJavaScriptEnabled;
    private boolean mAllowUniversalAccessFromFileURLs;
    private boolean mAllowFileAccessFromFileURLs;
    private PluginState mPluginState = PluginState.OFF;
    private boolean mJavaScriptCanOpenWindowsAutomatically;
    private String mDefaultTextEncodingName = "UTF-8";
    // Reduced mobile WebView UA: do not disclose the host model or claim
    // features of the (different) Android Chromium package.
    static final String DEFAULT_UA = defaultUserAgent();
    private String mUserAgentString = DEFAULT_UA;

    private static String defaultUserAgent() {
        String version = System.getenv("PENGUDROID_AURORA_CHROME_VERSION");
        // Older Qt hosts did not export the CEF version.
        if (version == null || !version.matches("[1-9][0-9]{1,3}(\\.[0-9]{1,6}){3}"))
            version = "126.0.0.0";
        return "Mozilla/5.0 (Linux; Android 10; K; wv) AppleWebKit/537.36 "
                + "(KHTML, like Gecko) Version/4.0 Chrome/" + version + " Mobile Safari/537.36";
    }
    private int mCacheMode = LOAD_DEFAULT;
    private int mMixedContentMode = MIXED_CONTENT_NEVER_ALLOW;
    private boolean mOffscreenPreRaster;
    private boolean mSafeBrowsingEnabled = true;
    private int mDisabledActionModeMenuItems;

    @Override public void setSupportZoom(boolean value) { mSupportZoom = value; }
    @Override public boolean supportZoom() { return mSupportZoom; }
    @Override public void setMediaPlaybackRequiresUserGesture(boolean value) { mMediaPlaybackRequiresUserGesture = value; }
    @Override public boolean getMediaPlaybackRequiresUserGesture() { return mMediaPlaybackRequiresUserGesture; }
    @Override public void setBuiltInZoomControls(boolean value) { mBuiltInZoomControls = value; }
    @Override public boolean getBuiltInZoomControls() { return mBuiltInZoomControls; }
    @Override public void setDisplayZoomControls(boolean value) { mDisplayZoomControls = value; }
    @Override public boolean getDisplayZoomControls() { return mDisplayZoomControls; }
    @Override public void setAllowFileAccess(boolean value) {}
    @Override public boolean getAllowFileAccess() { return mAllowFileAccess; }
    @Override public void setAllowContentAccess(boolean value) {}
    @Override public boolean getAllowContentAccess() { return mAllowContentAccess; }
    @Override public void setLoadWithOverviewMode(boolean value) { mLoadWithOverviewMode = value; }
    @Override public boolean getLoadWithOverviewMode() { return mLoadWithOverviewMode; }
    @Override public void setEnableSmoothTransition(boolean value) { mEnableSmoothTransition = value; }
    @Override public boolean enableSmoothTransition() { return mEnableSmoothTransition; }
    @Override public void setSaveFormData(boolean value) { mSaveFormData = value; }
    @Override public boolean getSaveFormData() { return mSaveFormData; }
    @Override public void setSavePassword(boolean value) {}
    @Override public boolean getSavePassword() { return mSavePassword; }
    @Override public void setTextZoom(int value) { mTextZoom = value; }
    @Override public int getTextZoom() { return mTextZoom; }
    @Override public void setDefaultZoom(ZoomDensity value) { mDefaultZoom = value; }
    @Override public ZoomDensity getDefaultZoom() { return mDefaultZoom; }
    @Override public void setLightTouchEnabled(boolean value) { mLightTouchEnabled = value; }
    @Override public boolean getLightTouchEnabled() { return mLightTouchEnabled; }
    @Override public void setUseWideViewPort(boolean value) { mUseWideViewPort = value; }
    @Override public boolean getUseWideViewPort() { return mUseWideViewPort; }
    @Override public void setSupportMultipleWindows(boolean value) {}
    @Override public boolean supportMultipleWindows() { return mSupportMultipleWindows; }
    @Override public void setLayoutAlgorithm(LayoutAlgorithm value) { mLayoutAlgorithm = value; }
    @Override public LayoutAlgorithm getLayoutAlgorithm() { return mLayoutAlgorithm; }
    @Override public void setStandardFontFamily(String value) { mStandardFontFamily = value; }
    @Override public String getStandardFontFamily() { return mStandardFontFamily; }
    @Override public void setFixedFontFamily(String value) { mFixedFontFamily = value; }
    @Override public String getFixedFontFamily() { return mFixedFontFamily; }
    @Override public void setSansSerifFontFamily(String value) { mSansSerifFontFamily = value; }
    @Override public String getSansSerifFontFamily() { return mSansSerifFontFamily; }
    @Override public void setSerifFontFamily(String value) { mSerifFontFamily = value; }
    @Override public String getSerifFontFamily() { return mSerifFontFamily; }
    @Override public void setCursiveFontFamily(String value) { mCursiveFontFamily = value; }
    @Override public String getCursiveFontFamily() { return mCursiveFontFamily; }
    @Override public void setFantasyFontFamily(String value) { mFantasyFontFamily = value; }
    @Override public String getFantasyFontFamily() { return mFantasyFontFamily; }
    @Override public void setMinimumFontSize(int value) { mMinimumFontSize = value; }
    @Override public int getMinimumFontSize() { return mMinimumFontSize; }
    @Override public void setMinimumLogicalFontSize(int value) { mMinimumLogicalFontSize = value; }
    @Override public int getMinimumLogicalFontSize() { return mMinimumLogicalFontSize; }
    @Override public void setDefaultFontSize(int value) { mDefaultFontSize = value; }
    @Override public int getDefaultFontSize() { return mDefaultFontSize; }
    @Override public void setDefaultFixedFontSize(int value) { mDefaultFixedFontSize = value; }
    @Override public int getDefaultFixedFontSize() { return mDefaultFixedFontSize; }
    @Override public void setLoadsImagesAutomatically(boolean value) { mLoadsImagesAutomatically = value; changed.run(); }
    @Override public boolean getLoadsImagesAutomatically() { return mLoadsImagesAutomatically; }
    @Override public void setBlockNetworkImage(boolean value) { mBlockNetworkImage = value; }
    @Override public boolean getBlockNetworkImage() { return mBlockNetworkImage; }
    @Override public void setBlockNetworkLoads(boolean value) { mBlockNetworkLoads = value; }
    @Override public boolean getBlockNetworkLoads() { return mBlockNetworkLoads; }
    @Override public void setJavaScriptEnabled(boolean value) { mJavaScriptEnabled = value; changed.run(); }
    @Override public void setAllowUniversalAccessFromFileURLs(boolean value) {}
    @Override public void setAllowFileAccessFromFileURLs(boolean value) {}
    @Override public void setPluginState(PluginState value) { mPluginState = value; }
    @Override public void setDatabasePath(String value) { mDatabasePath = value; }
    @Override public void setGeolocationDatabasePath(String value) {}
    @Override public void setDatabaseEnabled(boolean value) { mDatabaseEnabled = value; }
    @Override public void setDomStorageEnabled(boolean value) { mDomStorageEnabled = value; }
    @Override public boolean getDomStorageEnabled() { return mDomStorageEnabled; }
    @Override public String getDatabasePath() { return mDatabasePath; }
    @Override public boolean getDatabaseEnabled() { return mDatabaseEnabled; }
    @Override public void setGeolocationEnabled(boolean value) {}
    @Override public boolean getJavaScriptEnabled() { return mJavaScriptEnabled; }
    @Override public boolean getAllowUniversalAccessFromFileURLs() { return mAllowUniversalAccessFromFileURLs; }
    @Override public boolean getAllowFileAccessFromFileURLs() { return mAllowFileAccessFromFileURLs; }
    @Override public PluginState getPluginState() { return mPluginState; }
    @Override public void setJavaScriptCanOpenWindowsAutomatically(boolean value) {}
    @Override public boolean getJavaScriptCanOpenWindowsAutomatically() { return mJavaScriptCanOpenWindowsAutomatically; }
    @Override public void setDefaultTextEncodingName(String value) { mDefaultTextEncodingName = value; }
    @Override public String getDefaultTextEncodingName() { return mDefaultTextEncodingName; }
    @Override public void setUserAgentString(String value) {
        String ua = value == null || value.isEmpty() ? DEFAULT_UA : value;
        if (ua.equals(mUserAgentString)) return;
        mUserAgentString = ua;
        changed.run();
    }
    @Override public String getUserAgentString() { return mUserAgentString; }
    @Override public void setNeedInitialFocus(boolean value) {}
    @Override public void setRenderPriority(RenderPriority value) {}
    @Override public void setCacheMode(int value) { mCacheMode = value; }
    @Override public int getCacheMode() { return mCacheMode; }
    @Override public void setMixedContentMode(int value) {}
    @Override public int getMixedContentMode() { return mMixedContentMode; }
    @Override public void setOffscreenPreRaster(boolean value) { mOffscreenPreRaster = value; }
    @Override public boolean getOffscreenPreRaster() { return mOffscreenPreRaster; }
    @Override public void setSafeBrowsingEnabled(boolean value) { mSafeBrowsingEnabled = value; }
    @Override public boolean getSafeBrowsingEnabled() { return mSafeBrowsingEnabled; }
    @Override public void setDisabledActionModeMenuItems(int value) { mDisabledActionModeMenuItems = value; }
    @Override public int getDisabledActionModeMenuItems() { return mDisabledActionModeMenuItems; }
}
