package ai.storyteller.vectorcraft;

import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.ContentResolver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.SharedPreferences;
import android.database.Cursor;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.util.Log;
import android.widget.Toast;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.BufferedReader;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.io.PrintWriter;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.security.SecureRandom;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.UUID;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/**
 * Craft Dynamic Link v1 Android client for VectorCraft.
 *
 * - Auto-syncs fonts directly from CraftLauncher's signature ContentProvider (zero SAF setup!).
 * - Handles incoming craft://vectorcraft/... deep links and records active link epochs.
 * - Round-trips saved/updated linked files back to CraftLinkProvider, bumping epoch and sending
 *   signature-protected ACTION_ASSET_UPDATED broadcasts so consumer apps reload automatically
 *   (even after being killed for RAM by Android!).
 * - Hosts a lightweight loopback 127.0.0.1 control server with a 64-hex token for instant
 *   Split-Screen / Samsung DeX peer notifications (Craft Link v1 handshake).
 */
final class CraftLinkClient {
    private static final String TAG = "CraftLink-VectorCraft";
    private static final String AUTHORITY = "ai.storyteller.craftlink.provider";
    private static final String PERMISSION_ACCESS = "ai.storyteller.craftlink.permission.ACCESS";
    private static final String ACTION_ASSET_UPDATED = "ai.storyteller.craftlink.ACTION_ASSET_UPDATED";
    private static final String PREFS_LINKS = "craft_active_links";
    private static final String APP_ID = "vectorcraft";
    private static final String DEFAULT_EXT = "vcraft";

    interface FileCallback {
        void onFilesReceived(String[] localPaths);
        void onFontsSynced(String[] newPaths);
    }

    private final Activity activity;
    private final FileCallback callback;
    private final ExecutorService executor = Executors.newCachedThreadPool();
    private boolean receiverRegistered = false;
    private volatile boolean running = true;
    private ServerSocket liveSocket;
    private String liveToken = "";
    private int livePort = 0;

    private final BroadcastReceiver assetReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            if (intent == null || !ACTION_ASSET_UPDATED.equals(intent.getAction())) {
                return;
            }
            String sourceApp = intent.getStringExtra("source_app");
            if (APP_ID.equals(sourceApp)) {
                return;
            }
            checkUpdatedLinksAsync(false);
        }
    };

    CraftLinkClient(Activity activity, FileCallback callback) {
        this.activity = activity;
        this.callback = callback;
    }

    void onCreate(Intent initialIntent) {
        registerReceiver();
        startLiveControlServer();
        syncFontsFromLauncherAsync();
        handleIntent(initialIntent);
    }

    void onResume() {
        syncFontsFromLauncherAsync();
        checkUpdatedLinksAsync(false);
        registerPeerAsync();
    }

    void onPause() {
        pushModifiedLinksAsync(false);
    }

    void onDestroy() {
        running = false;
        if (receiverRegistered) {
            try {
                activity.unregisterReceiver(assetReceiver);
            } catch (Throwable ignored) {
            }
            receiverRegistered = false;
        }
        try {
            if (liveSocket != null) {
                liveSocket.close();
            }
        } catch (Throwable ignored) {
        }
        unregisterPeerSafe();
        executor.shutdownNow();
    }

    boolean handleIntent(Intent intent) {
        if (intent == null || !Intent.ACTION_VIEW.equals(intent.getAction())) {
            return false;
        }
        final Uri uri = intent.getData();
        if (uri == null || !"craft".equalsIgnoreCase(uri.getScheme())) {
            return false;
        }
        final String host = uri.getHost();
        if (host != null && !host.equalsIgnoreCase(APP_ID)) {
            return false;
        }
        executor.execute(() -> receiveCraftUri(uri));
        return true;
    }

    void handleAction(final int action) {
        switch (action) {
            case 1:
                pushModifiedLinksAsync(true);
                break;
            case 2:
                checkUpdatedLinksAsync(true);
                break;
            case 3:
                openUri("craft://launcher/hub");
                break;
            case 4:
                sendLatestOrOpen("effectcraft");
                break;
            case 5:
                sendLatestOrOpen("filmcraft");
                break;
            case 6:
                sendLatestOrOpen("vectorcraft");
                break;
            case 7:
                sendLatestOrOpen("photocraft");
                break;
            default:
                break;
        }
    }

    private void registerReceiver() {
        if (receiverRegistered) {
            return;
        }
        IntentFilter filter = new IntentFilter(ACTION_ASSET_UPDATED);
        try {
            if (Build.VERSION.SDK_INT >= 33) {
                activity.registerReceiver(assetReceiver, filter, PERMISSION_ACCESS, null, Context.RECEIVER_EXPORTED);
            } else {
                activity.registerReceiver(assetReceiver, filter, PERMISSION_ACCESS, null);
            }
            receiverRegistered = true;
        } catch (Throwable t) {
            Log.w(TAG, "registerReceiver failed", t);
        }
    }

    private void syncFontsFromLauncherAsync() {
        executor.execute(() -> {
            Uri fontsUri = Uri.parse("content://" + AUTHORITY + "/fonts");
            File targetDir = new File(activity.getFilesDir(), ".local/share/fonts");
            if (!targetDir.exists()) {
                //noinspection ResultOfMethodCallIgnored
                targetDir.mkdirs();
            }
            List<String> added = new ArrayList<>();
            ContentResolver cr = activity.getContentResolver();
            try (Cursor c = cr.query(fontsUri, new String[]{"name", "size", "uri", "mtime"}, null, null, null)) {
                if (c == null) {
                    return;
                }
                byte[] buf = new byte[16 * 1024];
                while (c.moveToNext()) {
                    String name = c.getString(0);
                    long size = c.getLong(1);
                    String fileUriStr = c.getString(2);
                    long remoteMtime = c.getColumnCount() > 3 ? c.getLong(3) : 0L;
                    if (name == null || name.isEmpty() || fileUriStr == null) {
                        continue;
                    }
                    File out = new File(targetDir, name.replaceAll("[^A-Za-z0-9._-]", "_"));
                    if (out.exists() && size > 0 && out.length() == size && (remoteMtime <= 0L || out.lastModified() >= remoteMtime)) {
                        continue;
                    }
                    try (InputStream in = cr.openInputStream(Uri.parse(fileUriStr));
                         OutputStream os = new FileOutputStream(out)) {
                        if (in != null) {
                            int n;
                            while ((n = in.read(buf)) > 0) {
                                os.write(buf, 0, n);
                            }
                            added.add(out.getAbsolutePath());
                        }
                    } catch (Throwable ignored) {
                    }
                }
            } catch (Throwable ignored) {
            }
            if (!added.isEmpty()) {
                callback.onFontsSynced(added.toArray(new String[0]));
            }
        });
    }

    private void receiveCraftUri(Uri uri) {
        String linkId = uri.getQueryParameter("link_id");
        String fileName = uri.getQueryParameter("file");
        String fromApp = uri.getQueryParameter("from");
        if (linkId == null || linkId.isEmpty()) {
            return;
        }
        String safeLink = linkId.replaceAll("[^A-Za-z0-9._-]", "_");
        if (fileName == null || fileName.isEmpty()) {
            fileName = safeLink + "." + DEFAULT_EXT;
        }
        String safeFile = fileName.replaceAll("[^A-Za-z0-9._-]", "_");
        File dir = new File(activity.getFilesDir(), "craft_links/" + safeLink);
        if (!dir.exists()) {
            //noinspection ResultOfMethodCallIgnored
            dir.mkdirs();
        }
        File local = new File(dir, safeFile);
        Uri contentUri = Uri.parse("content://" + AUTHORITY + "/files/links/" + safeLink + "/" + safeFile);
        long epoch = lookupLinkEpoch(safeLink);
        if (!copyFromUri(contentUri, local)) {
            toast("Não foi possível ler o vínculo do CraftLauncher.");
            return;
        }
        saveTrackedLink(local.getAbsolutePath(), safeLink, uri.toString(), fromApp != null ? fromApp : "craft", epoch, safeFile, local.lastModified());
        callback.onFilesReceived(new String[]{local.getAbsolutePath()});
        toast("Link recebido de " + (fromApp != null ? fromApp : "Craft") + " (v" + Math.max(1L, epoch) + ")");
    }

    private void sendLatestOrOpen(final String targetApp) {
        if (APP_ID.equals(targetApp)) {
            return;
        }
        executor.execute(() -> {
            File candidate = findMostRecentProjectOrLink();
            if (candidate == null) {
                openAppPackage("ai.storyteller." + targetApp + ".tablet");
                return;
            }
            String safeFile = candidate.getName().replaceAll("[^A-Za-z0-9._-]", "_");
            String linkId = findExistingLinkId(candidate.getAbsolutePath());
            if (linkId == null || linkId.isEmpty()) {
                linkId = UUID.randomUUID().toString();
            }
            String kind = (targetApp.equals("effectcraft") || targetApp.equals("filmcraft")) ? "comp" : "image";
            String moniker = "craft://" + targetApp + "/" + UUID.randomUUID().toString() + "/" + kind + "/" + safeFile
                    + "?link_id=" + linkId + "&file=" + safeFile + "&from=" + APP_ID;
            Uri dstUri = Uri.parse("content://" + AUTHORITY + "/files/links/" + linkId + "/" + safeFile);
            if (!copyToUri(candidate, dstUri)) {
                openAppPackage("ai.storyteller." + targetApp + ".tablet");
                return;
            }
            Bundle args = new Bundle();
            args.putString("link_id", linkId);
            args.putString("moniker", moniker);
            args.putString("source_app", APP_ID);
            args.putString("target_app", targetApp);
            args.putString("file_name", safeFile);
            args.putString("doc_name", candidate.getName());
            args.putString("format", kind);
            args.putBoolean("broadcast", true);
            long epoch = 1L;
            try {
                Bundle res = activity.getContentResolver().call(Uri.parse("content://" + AUTHORITY), "upsertLink", null, args);
                if (res != null) {
                    epoch = res.getLong("epoch", 1L);
                }
            } catch (Throwable t) {
                Log.w(TAG, "upsertLink failed", t);
                openAppPackage("ai.storyteller." + targetApp + ".tablet");
                return;
            }
            saveTrackedLink(candidate.getAbsolutePath(), linkId, moniker, targetApp, epoch, safeFile, candidate.lastModified());
            pingLivePeers(linkId, epoch);
            toast("Enviado para " + targetApp + " via Craft Link (v" + epoch + ")");
            openUri(moniker);
        });
    }

    private void pushModifiedLinksAsync(final boolean notifyIfNone) {
        executor.execute(() -> {
            SharedPreferences prefs = activity.getSharedPreferences(PREFS_LINKS, Context.MODE_PRIVATE);
            Map<String, ?> all = prefs.getAll();
            int pushed = 0;
            for (Map.Entry<String, ?> e : all.entrySet()) {
                String localPath = e.getKey();
                String meta = String.valueOf(e.getValue());
                String[] parts = meta.split("\\|", 6);
                if (parts.length < 6) {
                    continue;
                }
                String linkId = parts[0];
                String moniker = parts[1];
                String peerApp = parts[2];
                String fileName = parts[4];
                long savedMtime = parseLong(parts[5], 0L);
                File f = new File(localPath);
                if (!f.exists() || f.lastModified() <= savedMtime) {
                    continue;
                }
                Uri dstUri = Uri.parse("content://" + AUTHORITY + "/files/links/" + linkId + "/" + fileName);
                if (!copyToUri(f, dstUri)) {
                    continue;
                }
                Bundle args = new Bundle();
                args.putString("link_id", linkId);
                args.putString("moniker", moniker);
                args.putString("source_app", APP_ID);
                args.putString("target_app", peerApp);
                args.putString("file_name", fileName);
                args.putString("doc_name", f.getName());
                args.putString("format", "round-trip");
                args.putBoolean("broadcast", true);
                try {
                    Bundle res = activity.getContentResolver().call(Uri.parse("content://" + AUTHORITY), "upsertLink", null, args);
                    long newEpoch = res != null ? res.getLong("epoch", 1L) : 1L;
                    saveTrackedLink(localPath, linkId, moniker, peerApp, newEpoch, fileName, f.lastModified());
                    pingLivePeers(linkId, newEpoch);
                    pushed++;
                } catch (Throwable ignored) {
                }
            }
            if (notifyIfNone) {
                if (pushed > 0) {
                    toast("Sincronizado: " + pushed + " link(s) atualizado(s)!");
                } else {
                    toast("Nenhuma alteração local pendente para sincronizar.");
                }
            }
        });
    }

    private void checkUpdatedLinksAsync(final boolean showFeedback) {
        executor.execute(() -> {
            SharedPreferences prefs = activity.getSharedPreferences(PREFS_LINKS, Context.MODE_PRIVATE);
            Map<String, ?> all = prefs.getAll();
            if (all.isEmpty()) {
                if (showFeedback) {
                    toast("Nenhum vínculo craft:// ativo neste app.");
                }
                return;
            }
            JSONArray remoteArr;
            try {
                Bundle res = activity.getContentResolver().call(Uri.parse("content://" + AUTHORITY), "listLinks", null, null);
                String json = res != null ? res.getString("json", "[]") : "[]";
                remoteArr = new JSONArray(json);
            } catch (Throwable t) {
                if (showFeedback) {
                    toast("CraftLauncher indisponível para verificar links.");
                }
                return;
            }
            List<String> updatedPaths = new ArrayList<>();
            for (int i = 0; i < remoteArr.length(); i++) {
                JSONObject o = remoteArr.optJSONObject(i);
                if (o == null) {
                    continue;
                }
                String linkId = o.optString("link_id");
                long remoteEpoch = o.optLong("epoch", 0L);
                String fileUriStr = o.optString("file_uri");
                String fileName = o.optString("file_name");
                for (Map.Entry<String, ?> e : all.entrySet()) {
                    String localPath = e.getKey();
                    String[] parts = String.valueOf(e.getValue()).split("\\|", 6);
                    if (parts.length < 6 || !linkId.equals(parts[0])) {
                        continue;
                    }
                    long localEpoch = parseLong(parts[3], 0L);
                    if (remoteEpoch <= localEpoch) {
                        continue;
                    }
                    File local = new File(localPath);
                    if (copyFromUri(Uri.parse(fileUriStr), local)) {
                        saveTrackedLink(localPath, linkId, parts[1], parts[2], remoteEpoch, fileName, local.lastModified());
                        updatedPaths.add(localPath);
                    }
                }
            }
            if (!updatedPaths.isEmpty()) {
                callback.onFilesReceived(updatedPaths.toArray(new String[0]));
                toast("Link atualizado automaticamente (" + updatedPaths.size() + " arquivo(s))!");
            } else if (showFeedback) {
                toast("Todos os links estão na versão mais recente.");
            }
        });
    }

    private void startLiveControlServer() {
        executor.execute(() -> {
            try {
                byte[] tokenBytes = new byte[32];
                new SecureRandom().nextBytes(tokenBytes);
                StringBuilder sb = new StringBuilder(64);
                for (byte b : tokenBytes) {
                    sb.append(String.format(Locale.ROOT, "%02x", b));
                }
                liveToken = sb.toString();
                liveSocket = new ServerSocket(0, 8, InetAddress.getByName("127.0.0.1"));
                livePort = liveSocket.getLocalPort();
                registerPeerAsync();
                while (running && !liveSocket.isClosed()) {
                    Socket s = liveSocket.accept();
                    executor.execute(() -> handleLivePeer(s));
                }
            } catch (Throwable ignored) {
            }
        });
    }

    private void handleLivePeer(Socket socket) {
        try (Socket s = socket;
             BufferedReader in = new BufferedReader(new InputStreamReader(s.getInputStream(), StandardCharsets.UTF_8));
             PrintWriter out = new PrintWriter(s.getOutputStream(), true)) {
            s.setSoTimeout(3000);
            String authLine = in.readLine();
            if (authLine == null || !authLine.contains(liveToken)) {
                out.println("{\"id\":0,\"ok\":false,\"error\":\"authentication required\"}");
                return;
            }
            out.println("{\"id\":0,\"ok\":true,\"result\":{\"authenticated\":true}}");
            String cmd = in.readLine();
            if (cmd != null && cmd.contains("link.hello")) {
                out.println("{\"id\":1,\"ok\":true,\"result\":{\"app\":\"" + APP_ID + "\",\"protocol\":1,\"caps\":[\"events\",\"activate\",\"link.receive\"]}}");
                cmd = in.readLine();
            }
            if (cmd != null && (cmd.contains("link.changed") || cmd.contains("link.refresh"))) {
                checkUpdatedLinksAsync(false);
                out.println("{\"id\":2,\"ok\":true,\"result\":{\"refreshed\":true}}");
            }
        } catch (Throwable ignored) {
        }
    }

    private void registerPeerAsync() {
        if (livePort <= 0 || liveToken.isEmpty()) {
            return;
        }
        executor.execute(() -> {
            try {
                Bundle args = new Bundle();
                args.putString("app", APP_ID);
                args.putInt("port", livePort);
                args.putString("token", liveToken);
                activity.getContentResolver().call(Uri.parse("content://" + AUTHORITY), "registerPeer", null, args);
            } catch (Throwable ignored) {
            }
        });
    }

    private void unregisterPeerSafe() {
        final int port = livePort;
        if (port <= 0) {
            return;
        }
        final Context appCtx = activity.getApplicationContext();
        new Thread(() -> {
            try {
                Bundle args = new Bundle();
                args.putString("app", APP_ID);
                args.putInt("port", port);
                appCtx.getContentResolver().call(Uri.parse("content://" + AUTHORITY), "unregisterPeer", null, args);
            } catch (Throwable ignored) {
            }
        }, "craft-link-unregister").start();
    }

    private void pingLivePeers(String linkId, long epoch) {
        try {
            Bundle res = activity.getContentResolver().call(Uri.parse("content://" + AUTHORITY), "listPeers", null, null);
            String json = res != null ? res.getString("json", "[]") : "[]";
            JSONArray arr = new JSONArray(json);
            for (int i = 0; i < arr.length(); i++) {
                JSONObject p = arr.optJSONObject(i);
                if (p == null || APP_ID.equals(p.optString("app"))) {
                    continue;
                }
                int port = p.optInt("port", 0);
                String tok = p.optString("token", "");
                if (port <= 0 || tok.length() != 64) {
                    continue;
                }
                try (Socket s = new Socket("127.0.0.1", port);
                     PrintWriter out = new PrintWriter(s.getOutputStream(), true)) {
                    s.setSoTimeout(800);
                    out.println("{\"id\":0,\"method\":\"auth\",\"params\":{\"token\":\"" + tok + "\"}}");
                    out.println("{\"id\":2,\"method\":\"link.changed\",\"params\":{\"link_id\":\"" + linkId + "\",\"epoch\":" + epoch + "}}");
                } catch (Throwable ignored) {
                }
            }
        } catch (Throwable ignored) {
        }
    }

    private File findMostRecentProjectOrLink() {
        List<File> candidates = new ArrayList<>();
        collectRecentFiles(new File(activity.getFilesDir(), "craft_links"), 0, candidates);
        collectRecentFiles(new File(activity.getFilesDir(), "saf_imports"), 0, candidates);
        collectRecentFiles(new File(activity.getFilesDir(), "autosave"), 0, candidates);
        if (candidates.isEmpty()) {
            return null;
        }
        candidates.sort(Comparator.comparingLong(File::lastModified).reversed());
        return candidates.get(0);
    }

    private static void collectRecentFiles(File dir, int depth, List<File> out) {
        if (depth > 3 || dir == null || !dir.isDirectory()) {
            return;
        }
        File[] files = dir.listFiles();
        if (files == null) {
            return;
        }
        for (File f : files) {
            if (f.isDirectory()) {
                collectRecentFiles(f, depth + 1, out);
            } else if (f.isFile() && f.length() > 0) {
                out.add(f);
            }
        }
    }

    private long lookupLinkEpoch(String linkId) {
        try {
            Bundle res = activity.getContentResolver().call(Uri.parse("content://" + AUTHORITY), "listLinks", null, null);
            JSONArray arr = new JSONArray(res != null ? res.getString("json", "[]") : "[]");
            for (int i = 0; i < arr.length(); i++) {
                JSONObject o = arr.optJSONObject(i);
                if (o != null && linkId.equals(o.optString("link_id"))) {
                    return o.optLong("epoch", 1L);
                }
            }
        } catch (Throwable ignored) {
        }
        return 1L;
    }

    private String findExistingLinkId(String localPath) {
        String meta = activity.getSharedPreferences(PREFS_LINKS, Context.MODE_PRIVATE).getString(localPath, null);
        if (meta == null) {
            return null;
        }
        String[] parts = meta.split("\\|", 6);
        return parts.length >= 1 ? parts[0] : null;
    }

    private void saveTrackedLink(String localPath, String linkId, String moniker, String peerApp, long epoch, String fileName, long mtime) {
        String val = linkId + "|" + moniker + "|" + peerApp + "|" + epoch + "|" + fileName + "|" + mtime;
        activity.getSharedPreferences(PREFS_LINKS, Context.MODE_PRIVATE).edit().putString(localPath, val).apply();
    }

    private boolean copyFromUri(Uri uri, File dst) {
        try (InputStream in = activity.getContentResolver().openInputStream(uri);
             OutputStream out = new FileOutputStream(dst)) {
            if (in == null) {
                return false;
            }
            byte[] buf = new byte[32 * 1024];
            int n;
            while ((n = in.read(buf)) > 0) {
                out.write(buf, 0, n);
            }
            out.flush();
            return true;
        } catch (Throwable t) {
            Log.w(TAG, "copyFromUri failed: " + uri, t);
            return false;
        }
    }

    private boolean copyToUri(File src, Uri dst) {
        try (InputStream in = new FileInputStream(src);
             OutputStream out = activity.getContentResolver().openOutputStream(dst, "w")) {
            if (out == null) {
                return false;
            }
            byte[] buf = new byte[32 * 1024];
            int n;
            while ((n = in.read(buf)) > 0) {
                out.write(buf, 0, n);
            }
            out.flush();
            return true;
        } catch (Throwable t) {
            Log.w(TAG, "copyToUri failed: " + dst, t);
            return false;
        }
    }

    private void openUri(final String uriStr) {
        activity.runOnUiThread(() -> {
            try {
                Intent i = new Intent(Intent.ACTION_VIEW, Uri.parse(uriStr));
                i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                activity.startActivity(i);
            } catch (Throwable t) {
                toast("Instale o aplicativo de destino pelo CraftLauncher.");
            }
        });
    }

    private void openAppPackage(final String pkg) {
        activity.runOnUiThread(() -> {
            try {
                Intent i = activity.getPackageManager().getLaunchIntentForPackage(pkg);
                if (i != null) {
                    i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                    activity.startActivity(i);
                } else {
                    toast("Aplicativo não instalado no tablet.");
                }
            } catch (Throwable t) {
                toast("Não foi possível abrir o aplicativo.");
            }
        });
    }

    private void toast(final String msg) {
        activity.runOnUiThread(() -> Toast.makeText(activity, msg, Toast.LENGTH_SHORT).show());
    }

    private static long parseLong(String s, long fallback) {
        try {
            return Long.parseLong(s);
        } catch (Throwable ignored) {
            return fallback;
        }
    }
}
