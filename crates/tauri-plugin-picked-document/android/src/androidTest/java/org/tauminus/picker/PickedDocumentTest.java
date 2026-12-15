// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

package org.tauminus.picker;

import android.content.ContentProvider;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Context;
import android.content.pm.ProviderInfo;
import android.content.res.AssetFileDescriptor;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;

import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.filters.SdkSuppress;
import androidx.test.platform.app.InstrumentationRegistry;

import org.junit.Rule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;
import org.junit.runner.RunWith;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.io.FileInputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;

import static org.junit.Assert.*;

@RunWith(AndroidJUnit4.class)
@SdkSuppress(minSdkVersion = 29) // ContentResolver.wrap(ContentProvider)
public class PickedDocumentTest {
    @Rule public final TemporaryFolder temporary = new TemporaryFolder();
    private static final Uri SELECTION = Uri.parse("content://org.tauminus.fixture/document/473");

    private ContentResolver provider(File backing, long offset, long length, String name) {
        return provider(() -> new AssetFileDescriptor(
                ParcelFileDescriptor.open(backing, ParcelFileDescriptor.MODE_READ_ONLY), offset, length), name);
    }

    private interface OpenAsset { AssetFileDescriptor open() throws FileNotFoundException; }

    private ContentResolver provider(OpenAsset open, String name) {
        ContentProvider provider = new ContentProvider() {
            @Override public boolean onCreate() { return true; }
            @Override public String getType(Uri uri) { return "application/octet-stream"; }
            @Override public Uri insert(Uri uri, ContentValues values) { throw new UnsupportedOperationException(); }
            @Override public int delete(Uri uri, String clause, String[] args) { throw new UnsupportedOperationException(); }
            @Override public int update(Uri uri, ContentValues values, String clause, String[] args) { throw new UnsupportedOperationException(); }
            @Override public Cursor query(Uri uri, String[] columns, String clause, String[] args, String order) {
                assertEquals(SELECTION, uri);
                assertArrayEquals(new String[]{OpenableColumns.DISPLAY_NAME}, columns);
                MatrixCursor cursor = new MatrixCursor(columns);
                cursor.addRow(new Object[]{name});
                return cursor;
            }
            @Override public AssetFileDescriptor openAssetFile(Uri uri, String mode) throws FileNotFoundException {
                assertEquals(SELECTION, uri);
                assertEquals("r", mode);
                return open.open();
            }
        };
        Context context = InstrumentationRegistry.getInstrumentation().getTargetContext();
        ProviderInfo info = new ProviderInfo();
        info.authority = SELECTION.getAuthority();
        provider.attachInfo(context, info);
        return ContentResolver.wrap(provider);
    }

    @Test public void selectedRegionAndDisplayNameReachTheUploadStream() throws Exception {
        File backing = temporary.newFile("provider-storage");
        byte[] expected = {0, 10, (byte) 255, 13};
        Files.write(backing.toPath(), new byte[]{55, 66, 0, 10, (byte) 255, 13, 77, 88});
        ByteArrayOutputStream received = new ByteArrayOutputStream();
        String name = PickedDocument.copy(provider(backing, 2, 4, "Photo 1.png"), SELECTION, received, 4, new ProviderReads.Control());
        assertEquals("Photo 1.png", name);
        assertArrayEquals(expected, received.toByteArray());
    }

    private static final class Result implements ProviderReads.Reply {
        final LinkedBlockingQueue<String> replies = new LinkedBlockingQueue<>();
        public void complete(String name) { replies.add("ok:" + name); }
        public void reject(String message) { replies.add("error:" + message); }
        String next() throws InterruptedException {
            String answer = replies.poll(10, TimeUnit.SECONDS);
            assertNotNull("no result from native selection", answer);
            return answer;
        }
    }

    @Test public void replacementCanNeverReceiveOrReplaceTheOriginalHandle() throws Exception {
        File backing = temporary.newFile("storage");
        Files.write(backing.toPath(), new byte[]{55, 1, 2, 77});
        File path = temporary.newFile("document");
        ParcelFileDescriptor original = ParcelFileDescriptor.open(path, ParcelFileDescriptor.MODE_READ_WRITE);
        try (FileInputStream receiver = new ParcelFileDescriptor.AutoCloseInputStream(original)) {
            assertTrue(path.delete());
            Files.write(path.toPath(), new byte[]{91, 92});
            Result result = new Result();
            new ProviderReads(10_000).start(provider(backing, 1, 2, "sample"), SELECTION,
                    original.getFd(), 2, result);
            assertEquals("ok:sample", result.next());
            assertArrayEquals(new byte[]{91, 92}, Files.readAllBytes(path.toPath()));
            receiver.getChannel().position(0);
            assertEquals(1, receiver.read());
            assertEquals(2, receiver.read());
            assertEquals(-1, receiver.read());
            assertTrue(original.getFileDescriptor().valid());
        }
    }

    @Test public void aSilentSelectionClosesItsGrantAndReleasesTheNextSelection() throws Exception {
        for (boolean cancel : new boolean[]{true, false}) {
            File backing = temporary.newFile();
            Files.write(backing.toPath(), new byte[]{55, 1, 2, 77});
            CountDownLatch reading = new CountDownLatch(1);
            ParcelFileDescriptor[] pipe = ParcelFileDescriptor.createPipe();
            ContentResolver silent = provider(() -> {
                reading.countDown();
                return new AssetFileDescriptor(pipe[0], 0, AssetFileDescriptor.UNKNOWN_LENGTH);
            }, "silent");
            ProviderReads reads = new ProviderReads(cancel ? 10_000 : 2_000);
            File first = temporary.newFile();
            File second = temporary.newFile();
            try (ParcelFileDescriptor firstFd = ParcelFileDescriptor.open(first, ParcelFileDescriptor.MODE_READ_WRITE);
                 ParcelFileDescriptor nextFd = ParcelFileDescriptor.open(second, ParcelFileDescriptor.MODE_READ_WRITE)) {
                Result original = new Result();
                reads.start(silent, SELECTION, firstFd.getFd(), 4, original);
                assertTrue("provider opened the silent pipe", reading.await(10, TimeUnit.SECONDS));
                assertNull(original.replies.poll(100, TimeUnit.MILLISECONDS));
                Result busy = new Result();
                reads.start(silent, SELECTION, nextFd.getFd(), 4, busy);
                assertEquals("error:A document selection is already in progress.", busy.next());
                if (cancel) reads.cancel();
                assertEquals("error:The document selection was cancelled or timed out.", original.next());
                Result next = new Result();
                reads.start(provider(backing, 1, 2, "next"), SELECTION, nextFd.getFd(), 2, next);
                assertEquals("ok:next", next.next());
                long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(3);
                while (readEndOpen(pipe[0]) && System.nanoTime() < deadline) Thread.sleep(10);
                assertFalse("selected descriptor closed while writer is still silent", readEndOpen(pipe[0]));
                assertEquals(0, first.length());
                assertArrayEquals(new byte[]{1, 2}, Files.readAllBytes(second.toPath()));
                assertTrue(original.replies.isEmpty());
                assertTrue(busy.replies.isEmpty());
            } finally {
                reads.cancel();
                pipe[1].close();
                pipe[0].close();
            }
        }
    }

    private static boolean readEndOpen(ParcelFileDescriptor end) {
        try {
            return end.getFileDescriptor() != null && end.getFileDescriptor().valid();
        } catch (IllegalStateException closed) {
            return false;
        }
    }

    @Test public void unknownLengthIsBoundedAndTheOpaqueIdIsNeverUsedAsTheName() throws Exception {
        File backing = temporary.newFile("provider-storage");
        Files.write(backing.toPath(), "abc".getBytes(StandardCharsets.UTF_8));
        ContentResolver resolver = provider(backing, 0, AssetFileDescriptor.UNKNOWN_LENGTH, null);
        ByteArrayOutputStream received = new ByteArrayOutputStream();
        assertEquals("upload", PickedDocument.copy(resolver, SELECTION, received, 3, new ProviderReads.Control()));
        assertArrayEquals(Files.readAllBytes(backing.toPath()), received.toByteArray());
        received.reset();
        try {
            PickedDocument.copy(resolver, SELECTION, received, 2, new ProviderReads.Control());
            fail("an unknown-length stream exceeded the limit");
        } catch (IOException expected) {
            assertEquals(0, received.size());
        }
    }

    @Test public void declaredLengthCannotExceedTheLimitOrTheAvailableBytes() throws Exception {
        File backing = temporary.newFile("provider-storage");
        Files.write(backing.toPath(), new byte[]{1, 2, 3});
        ByteArrayOutputStream received = new ByteArrayOutputStream();
        try {
            PickedDocument.copy(provider(backing, 0, 3, "sample"), SELECTION, received, 2, new ProviderReads.Control());
            fail("declared length exceeded the limit");
        } catch (IOException expected) {
            assertEquals(0, received.size());
        }
        try {
            PickedDocument.copy(provider(backing, 2, 2, "sample"), SELECTION, received, 2, new ProviderReads.Control());
            fail("declared region ended early");
        } catch (IOException expected) {
            assertArrayEquals(new byte[]{3}, received.toByteArray());
        }
    }
}
