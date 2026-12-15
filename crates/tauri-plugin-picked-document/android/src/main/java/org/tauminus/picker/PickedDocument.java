// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

package org.tauminus.picker;

import android.content.ContentResolver;
import android.content.res.AssetFileDescriptor;
import android.database.Cursor;
import android.net.Uri;
import android.os.CancellationSignal;
import android.provider.OpenableColumns;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;

final class PickedDocument {
    private PickedDocument() {}

    static String copy(ContentResolver resolver, Uri uri, OutputStream output, long limit,
                       ProviderReads.Control control) throws IOException {
        if (!ContentResolver.SCHEME_CONTENT.equals(uri.getScheme()) || limit < 0) {
            throw new IOException("Invalid document selection");
        }
        control.check();
        String name = displayName(resolver, uri, control.signal);
        try (AssetFileDescriptor asset = resolver.openAssetFileDescriptor(uri, "r", control.signal)) {
            if (asset == null || asset.getDeclaredLength() > limit) {
                throw new IOException("Document unavailable or too large");
            }
            control.attach(asset);
            // The descriptor may cover several documents. Its stream honors the selected region.
            try (InputStream source = asset.createInputStream()) {
                byte[] buffer = new byte[64 * 1024];
                long total = 0;
                int count;
                while ((count = source.read(buffer)) != -1) {
                    control.check();
                    if (count == 0 || count > limit - total) {
                        throw new IOException("Document exceeds upload limit or stopped reading");
                    }
                    output.write(buffer, 0, count);
                    total += count;
                }
                if (asset.getDeclaredLength() >= 0 && total != asset.getDeclaredLength()) {
                    throw new IOException("Document ended before its declared length");
                }
            } finally {
                control.detach();
            }
        }
        return name;
    }

    private static String displayName(ContentResolver resolver, Uri uri, CancellationSignal cancel) {
        String column = OpenableColumns.DISPLAY_NAME;
        try (Cursor cursor = resolver.query(uri, new String[]{column}, null, null, null, cancel)) {
            if (cursor != null && cursor.moveToFirst()) {
                int index = cursor.getColumnIndex(column);
                if (index >= 0 && !cursor.isNull(index)) {
                    String name = cursor.getString(index);
                    if (name != null && !name.isEmpty()
                            && name.indexOf('/') < 0 && name.indexOf('\\') < 0) return name;
                }
            }
        } catch (UnsupportedOperationException | IllegalArgumentException ignored) {
            // Some providers only implement opening the stream.
        }
        return "upload";
    }
}
