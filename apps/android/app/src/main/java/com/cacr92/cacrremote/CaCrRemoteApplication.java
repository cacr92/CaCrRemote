package com.cacr92.cacrremote;

import android.app.Application;

/** Initialize localization before any activity, background service or model. */
public final class CaCrRemoteApplication extends Application {
    @Override public void onCreate() {
        super.onCreate();
        L10n.initialize(this);
    }
}
