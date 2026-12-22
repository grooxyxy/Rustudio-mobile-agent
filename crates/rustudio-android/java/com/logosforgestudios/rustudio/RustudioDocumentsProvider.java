package com.logosforgestudios.rustudio;

import android.content.Context;
import android.content.pm.ApplicationInfo;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.CancellationSignal;
import android.os.Handler;
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import android.provider.DocumentsContract;
import android.provider.DocumentsContract.Document;
import android.provider.DocumentsContract.Root;
import android.provider.DocumentsProvider;
import android.util.Log;
import android.webkit.MimeTypeMap;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileNotFoundException;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.file.Files;
import java.util.Arrays;
import java.util.Comparator;
import java.util.Locale;

/**
 * Storage Access Framework (SAF) DocumentsProvider exposing Rustudio's app data
 * directories to the Android Files app and any SAF-compatible file manager
 * (ZArchiver, Material Files, MT Manager, MiXplorer, etc.) without root or ADB.
 *
 * Exposed roots:
 *   - "internal": Context.getFilesDir() (config, state, resources, crashes)
 *   - "external": Context.getExternalFilesDir(null) (places, content, Pictures)
 *   - "content":  Context.getExternalFilesDir(null)/content (local rbxasset:// overlay)
 *   - "cache":    Context.getCacheDir() (asset caches)
 */
public class RustudioDocumentsProvider extends DocumentsProvider {
    private static final String TAG = "RustudioSAF";
    public static final String AUTHORITY = "com.logosforgestudios.rustudio.documents";

    private static final String ROOT_ID_INTERNAL = "internal";
    private static final String ROOT_ID_EXTERNAL = "external";
    private static final String ROOT_ID_CONTENT = "content";
    private static final String ROOT_ID_CACHE = "cache";

    private static final String[] DEFAULT_ROOT_PROJECTION = new String[] {
        Root.COLUMN_ROOT_ID,
        Root.COLUMN_MIME_TYPES,
        Root.COLUMN_FLAGS,
        Root.COLUMN_ICON,
        Root.COLUMN_TITLE,
        Root.COLUMN_SUMMARY,
        Root.COLUMN_DOCUMENT_ID,
        Root.COLUMN_AVAILABLE_BYTES
    };

    private static final String[] DEFAULT_DOCUMENT_PROJECTION = new String[] {
        Document.COLUMN_DOCUMENT_ID,
        Document.COLUMN_MIME_TYPE,
        Document.COLUMN_DISPLAY_NAME,
        Document.COLUMN_LAST_MODIFIED,
        Document.COLUMN_FLAGS,
        Document.COLUMN_SIZE
    };

    private static final int COPY_BUFFER_SIZE = 64 * 1024;

    @Override
    public boolean onCreate() {
        return true;
    }

    @Override
    public Cursor queryRoots(String[] projection) throws FileNotFoundException {
        final Context context = getContext();
        if (context == null) {
            throw new FileNotFoundException("Provider context unavailable");
        }

        final MatrixCursor result = new MatrixCursor(resolveRootProjection(projection));
        final ApplicationInfo appInfo = context.getApplicationInfo();
        final int iconRes = appInfo != null ? appInfo.icon : 0;

        final File filesDir = context.getFilesDir();
        if (filesDir != null) {
            ensureDirExists(filesDir);
            addRootRow(result, ROOT_ID_INTERNAL, "Rustudio", "App Data (Settings, State, Logs)", filesDir, iconRes);
        }

        final File externalDir = context.getExternalFilesDir(null);
        if (externalDir != null) {
            ensureDirExists(externalDir);
            if (externalDir.isDirectory()) {
                addRootRow(result, ROOT_ID_EXTERNAL, "Rustudio", "External Data (Places, Assets)", externalDir, iconRes);
                final File contentDir = new File(externalDir, "content");
                ensureDirExists(contentDir);
                if (contentDir.isDirectory()) {
                    addRootRow(result, ROOT_ID_CONTENT, "Rustudio Content", "Local Content (rbxasset://)", contentDir, iconRes);
                }
            }
        }

        final File cacheDir = context.getCacheDir();
        if (cacheDir != null) {
            ensureDirExists(cacheDir);
            if (cacheDir.isDirectory()) {
                addRootRow(result, ROOT_ID_CACHE, "Rustudio", "Cache", cacheDir, iconRes);
            }
        }

        return result;
    }

    @Override
    public Cursor queryDocument(String documentId, String[] projection) throws FileNotFoundException {
        final MatrixCursor result = new MatrixCursor(resolveDocumentProjection(projection));
        final File file = getFileForDocId(documentId);
        includeFile(result, documentId, file);
        return result;
    }

    @Override
    public Cursor queryChildDocuments(String parentDocumentId, String[] projection, String sortOrder)
            throws FileNotFoundException {
        final MatrixCursor result = new MatrixCursor(resolveDocumentProjection(projection));
        final String rootId = extractRootId(parentDocumentId);
        final File rootDir = getRootDir(rootId);
        final File parent = getFileForDocId(parentDocumentId);

        if (!parent.isDirectory()) {
            throw new FileNotFoundException("Parent is not a directory: " + parentDocumentId);
        }

        final File[] children = parent.listFiles();
        if (children != null) {
            Arrays.sort(children, new Comparator<File>() {
                @Override
                public int compare(File a, File b) {
                    final boolean aDir = a.isDirectory();
                    final boolean bDir = b.isDirectory();
                    if (aDir != bDir) {
                        return aDir ? -1 : 1;
                    }
                    return a.getName().compareToIgnoreCase(b.getName());
                }
            });

            for (File child : children) {
                try {
                    final String childDocId = getDocIdForFile(rootId, rootDir, child);
                    includeFile(result, childDocId, child);
                } catch (IOException e) {
                    Log.w(TAG, "Skipping inaccessible child: " + child.getName(), e);
                }
            }
        }

        final Context context = getContext();
        if (context != null) {
            final Uri notifyUri = DocumentsContract.buildChildDocumentsUri(AUTHORITY, parentDocumentId);
            result.setNotificationUri(context.getContentResolver(), notifyUri);
        }

        return result;
    }

    @Override
    public ParcelFileDescriptor openDocument(String documentId, String mode, CancellationSignal signal)
            throws FileNotFoundException {
        final File file = getFileForDocId(documentId);
        if (file.isDirectory()) {
            throw new FileNotFoundException("Cannot open a directory as a file: " + documentId);
        }

        final int accessMode = ParcelFileDescriptor.parseMode(mode);
        final boolean isWrite = mode != null && mode.indexOf('w') != -1;

        if (!isWrite) {
            return ParcelFileDescriptor.open(file, accessMode);
        }

        final String parentDocId = getParentDocumentId(documentId);
        try {
            final Handler handler = new Handler(Looper.getMainLooper());
            return ParcelFileDescriptor.open(file, accessMode, handler, new ParcelFileDescriptor.OnCloseListener() {
                @Override
                public void onClose(IOException e) {
                    notifyParentChanged(parentDocId);
                }
            });
        } catch (IOException e) {
            throw new FileNotFoundException("Failed to open document for writing: " + documentId + " (" + e.getMessage() + ")");
        }
    }

    @Override
    public String createDocument(String parentDocumentId, String mimeType, String displayName)
            throws FileNotFoundException {
        final String rootId = extractRootId(parentDocumentId);
        final File rootDir = getRootDir(rootId);
        final File parent = getFileForDocId(parentDocumentId);

        if (!parent.isDirectory()) {
            throw new FileNotFoundException("Parent is not a directory: " + parentDocumentId);
        }

        final boolean isDirectory = Document.MIME_TYPE_DIR.equals(mimeType);
        final String cleanName = sanitizeDisplayName(displayName);
        final File target = resolveUniqueChild(parent, cleanName, isDirectory);

        try {
            final File canonicalRoot = rootDir.getCanonicalFile();
            final File canonicalTarget = target.getCanonicalFile();
            if (!isWithinRoot(canonicalRoot, canonicalTarget) || canonicalTarget.equals(canonicalRoot)) {
                throw new FileNotFoundException("Invalid target path: " + cleanName);
            }

            if (isDirectory) {
                if (!target.mkdir()) {
                    throw new FileNotFoundException("Failed to create directory: " + target.getName());
                }
            } else {
                if (!target.createNewFile()) {
                    throw new FileNotFoundException("Failed to create file: " + target.getName());
                }
            }

            notifyParentChanged(parentDocumentId);
            return getDocIdForFile(rootId, rootDir, target);
        } catch (FileNotFoundException e) {
            throw e;
        } catch (IOException e) {
            throw new FileNotFoundException("Failed to create document: " + e.getMessage());
        }
    }

    @Override
    public void deleteDocument(String documentId) throws FileNotFoundException {
        if (isRootDocumentId(documentId)) {
            throw new FileNotFoundException("Refusing to delete root directory: " + documentId);
        }

        final String rootId = extractRootId(documentId);
        final File rootDir = getRootDir(rootId);
        final File target = getFileForDocId(documentId);

        try {
            if (target.getCanonicalFile().equals(rootDir.getCanonicalFile())) {
                throw new FileNotFoundException("Refusing to delete root directory: " + documentId);
            }
        } catch (FileNotFoundException e) {
            throw e;
        } catch (IOException e) {
            throw new FileNotFoundException("Failed to resolve canonical path: " + e.getMessage());
        }

        final String parentDocId = getParentDocumentId(documentId);
        if (!deleteRecursively(target)) {
            throw new FileNotFoundException("Failed to delete document: " + documentId);
        }

        notifyParentChanged(parentDocId);
    }

    @Override
    public void removeDocument(String documentId, String parentDocumentId) throws FileNotFoundException {
        deleteDocument(documentId);
    }

    @Override
    public String renameDocument(String documentId, String displayName) throws FileNotFoundException {
        if (isRootDocumentId(documentId)) {
            throw new FileNotFoundException("Refusing to rename root directory: " + documentId);
        }

        final String rootId = extractRootId(documentId);
        final File rootDir = getRootDir(rootId);
        final File source = getFileForDocId(documentId);
        final File parent = source.getParentFile();

        if (parent == null) {
            throw new FileNotFoundException("Cannot rename root directory: " + documentId);
        }

        final String cleanName = sanitizeDisplayName(displayName);
        final File dest = new File(parent, cleanName);

        try {
            final File canonicalRoot = rootDir.getCanonicalFile();
            final File canonicalSource = source.getCanonicalFile();
            final File canonicalDest = dest.getCanonicalFile();

            if (canonicalSource.equals(canonicalRoot) || !isWithinRoot(canonicalRoot, canonicalDest)) {
                throw new FileNotFoundException("Invalid rename destination: " + cleanName);
            }
            if (dest.exists() && !canonicalDest.equals(canonicalSource)) {
                throw new FileNotFoundException("A file with that name already exists: " + cleanName);
            }
            if (!source.renameTo(dest)) {
                throw new FileNotFoundException("Failed to rename document: " + documentId);
            }

            final String parentDocId = getDocIdForFile(rootId, rootDir, parent);
            notifyParentChanged(parentDocId);
            return getDocIdForFile(rootId, rootDir, dest);
        } catch (FileNotFoundException e) {
            throw e;
        } catch (IOException e) {
            throw new FileNotFoundException("Failed to rename document: " + e.getMessage());
        }
    }

    @Override
    public String copyDocument(String sourceDocumentId, String targetParentDocumentId)
            throws FileNotFoundException {
        final File source = getFileForDocId(sourceDocumentId);
        final String targetRootId = extractRootId(targetParentDocumentId);
        final File targetRootDir = getRootDir(targetRootId);
        final File targetParent = getFileForDocId(targetParentDocumentId);

        if (!targetParent.isDirectory()) {
            throw new FileNotFoundException("Target parent is not a directory: " + targetParentDocumentId);
        }

        try {
            final File canonicalSource = source.getCanonicalFile();
            final File canonicalTargetParent = targetParent.getCanonicalFile();

            if (source.isDirectory() && isWithinRoot(canonicalSource, canonicalTargetParent)) {
                throw new FileNotFoundException("Cannot copy a directory into itself");
            }

            final File dest = resolveUniqueChild(targetParent, source.getName(), source.isDirectory());
            final File canonicalDest = dest.getCanonicalFile();
            if (!isWithinRoot(targetRootDir.getCanonicalFile(), canonicalDest)) {
                throw new FileNotFoundException("Copy destination outside allowed root");
            }

            copyRecursively(source, dest);
            notifyParentChanged(targetParentDocumentId);
            return getDocIdForFile(targetRootId, targetRootDir, dest);
        } catch (FileNotFoundException e) {
            throw e;
        } catch (IOException e) {
            throw new FileNotFoundException("Failed to copy document: " + e.getMessage());
        }
    }

    @Override
    public String moveDocument(String sourceDocumentId, String sourceParentDocumentId, String targetParentDocumentId)
            throws FileNotFoundException {
        if (isRootDocumentId(sourceDocumentId)) {
            throw new FileNotFoundException("Refusing to move root directory: " + sourceDocumentId);
        }

        final File source = getFileForDocId(sourceDocumentId);
        final String targetRootId = extractRootId(targetParentDocumentId);
        final File targetRootDir = getRootDir(targetRootId);
        final File targetParent = getFileForDocId(targetParentDocumentId);

        if (!targetParent.isDirectory()) {
            throw new FileNotFoundException("Target parent is not a directory: " + targetParentDocumentId);
        }

        try {
            final File canonicalSource = source.getCanonicalFile();
            final File canonicalTargetParent = targetParent.getCanonicalFile();

            if (source.isDirectory() && isWithinRoot(canonicalSource, canonicalTargetParent)) {
                throw new FileNotFoundException("Cannot move a directory into itself");
            }

            final File dest = resolveUniqueChild(targetParent, source.getName(), source.isDirectory());
            final File canonicalDest = dest.getCanonicalFile();
            if (!isWithinRoot(targetRootDir.getCanonicalFile(), canonicalDest)) {
                throw new FileNotFoundException("Move destination outside allowed root");
            }

            if (!source.renameTo(dest)) {
                copyRecursively(source, dest);
                if (!deleteRecursively(source)) {
                    Log.w(TAG, "Moved via copy but failed to remove original: " + sourceDocumentId);
                }
            }

            notifyParentChanged(sourceParentDocumentId);
            notifyParentChanged(targetParentDocumentId);
            return getDocIdForFile(targetRootId, targetRootDir, dest);
        } catch (FileNotFoundException e) {
            throw e;
        } catch (IOException e) {
            throw new FileNotFoundException("Failed to move document: " + e.getMessage());
        }
    }

    @Override
    public boolean isChildDocument(String parentDocumentId, String documentId) {
        if (parentDocumentId == null || documentId == null) {
            return false;
        }
        try {
            final String parentRoot = extractRootId(parentDocumentId);
            final String childRoot = extractRootId(documentId);
            if (!parentRoot.equals(childRoot)) {
                return false;
            }
            final File parentFile = getFileForDocId(parentDocumentId).getCanonicalFile();
            final File childFile = getFileForDocId(documentId).getCanonicalFile();
            return isWithinRoot(parentFile, childFile);
        } catch (IOException e) {
            return false;
        }
    }

    private void addRootRow(MatrixCursor result, String rootId, String title, String summary, File dir, int iconRes) {
        final MatrixCursor.RowBuilder row = result.newRow();
        row.add(Root.COLUMN_ROOT_ID, rootId);
        row.add(Root.COLUMN_DOCUMENT_ID, rootId + ":");
        row.add(Root.COLUMN_TITLE, title);
        row.add(Root.COLUMN_SUMMARY, summary);
        row.add(Root.COLUMN_MIME_TYPES, "*/*");
        row.add(Root.COLUMN_FLAGS,
                Root.FLAG_SUPPORTS_CREATE | Root.FLAG_SUPPORTS_IS_CHILD | Root.FLAG_LOCAL_ONLY);
        row.add(Root.COLUMN_AVAILABLE_BYTES, dir.getUsableSpace());
        row.add(Root.COLUMN_ICON, iconRes);
    }

    private void includeFile(MatrixCursor result, String docId, File file) {
        final boolean isRoot = isRootDocumentId(docId);
        final boolean isDir = file.isDirectory();
        int flags = 0;

        if (isDir) {
            if (file.canWrite()) {
                flags |= Document.FLAG_DIR_SUPPORTS_CREATE;
            }
        } else {
            if (file.canWrite()) {
                flags |= Document.FLAG_SUPPORTS_WRITE;
            }
        }

        if (!isRoot) {
            final File parent = file.getParentFile();
            if (parent != null && parent.canWrite()) {
                flags |= Document.FLAG_SUPPORTS_DELETE
                        | Document.FLAG_SUPPORTS_REMOVE
                        | Document.FLAG_SUPPORTS_RENAME
                        | Document.FLAG_SUPPORTS_COPY
                        | Document.FLAG_SUPPORTS_MOVE;
            }
        }

        final String displayName;
        if (isRoot) {
            if ((ROOT_ID_EXTERNAL + ":").equals(docId)) {
                displayName = "Rustudio External Data";
            } else if ((ROOT_ID_CONTENT + ":").equals(docId)) {
                displayName = "Rustudio Content";
            } else if ((ROOT_ID_CACHE + ":").equals(docId)) {
                displayName = "Rustudio Cache";
            } else {
                displayName = "Rustudio App Data";
            }
        } else {
            displayName = file.getName();
        }

        final MatrixCursor.RowBuilder row = result.newRow();
        row.add(Document.COLUMN_DOCUMENT_ID, docId);
        row.add(Document.COLUMN_DISPLAY_NAME, displayName);
        row.add(Document.COLUMN_SIZE, isDir ? 0L : file.length());
        row.add(Document.COLUMN_MIME_TYPE, isDir ? Document.MIME_TYPE_DIR : getMimeType(file));
        row.add(Document.COLUMN_LAST_MODIFIED, file.lastModified());
        row.add(Document.COLUMN_FLAGS, flags);
    }

    private File getRootDir(String rootId) throws FileNotFoundException {
        final Context context = getContext();
        if (context == null) {
            throw new FileNotFoundException("Provider context unavailable");
        }

        final File dir;
        if (ROOT_ID_INTERNAL.equals(rootId)) {
            dir = context.getFilesDir();
        } else if (ROOT_ID_EXTERNAL.equals(rootId)) {
            dir = context.getExternalFilesDir(null);
        } else if (ROOT_ID_CONTENT.equals(rootId)) {
            final File externalDir = context.getExternalFilesDir(null);
            dir = externalDir != null ? new File(externalDir, "content") : null;
        } else if (ROOT_ID_CACHE.equals(rootId)) {
            dir = context.getCacheDir();
        } else {
            throw new FileNotFoundException("Unknown root ID: " + rootId);
        }

        if (dir == null) {
            throw new FileNotFoundException("Storage root unavailable: " + rootId);
        }
        ensureDirExists(dir);
        if (!dir.isDirectory()) {
            throw new FileNotFoundException("Storage root is not a directory: " + rootId);
        }
        return dir;
    }

    private File getFileForDocId(String docId) throws FileNotFoundException {
        if (docId == null) {
            throw new FileNotFoundException("Null document ID");
        }
        final int split = docId.indexOf(':');
        if (split <= 0) {
            throw new FileNotFoundException("Malformed document ID: " + docId);
        }

        final String rootId = docId.substring(0, split);
        final String relPath = docId.substring(split + 1);
        if (relPath.indexOf('\0') >= 0) {
            throw new FileNotFoundException("Invalid document ID: " + docId);
        }

        final File rootDir = getRootDir(rootId);
        try {
            final File canonicalRoot = rootDir.getCanonicalFile();
            if (relPath.isEmpty()) {
                return canonicalRoot;
            }
            final File target = new File(canonicalRoot, relPath);
            final File canonicalTarget = target.getCanonicalFile();
            if (!isWithinRoot(canonicalRoot, canonicalTarget)) {
                throw new FileNotFoundException("Access denied outside root: " + docId);
            }
            if (!canonicalTarget.exists()) {
                throw new FileNotFoundException("Document not found: " + docId);
            }
            return canonicalTarget;
        } catch (FileNotFoundException e) {
            throw e;
        } catch (IOException e) {
            throw new FileNotFoundException("Failed to resolve document ID " + docId + ": " + e.getMessage());
        }
    }

    private static String extractRootId(String docId) throws FileNotFoundException {
        if (docId == null) {
            throw new FileNotFoundException("Null document ID");
        }
        final int split = docId.indexOf(':');
        if (split <= 0) {
            throw new FileNotFoundException("Malformed document ID: " + docId);
        }
        return docId.substring(0, split);
    }

    private static String getDocIdForFile(String rootId, File rootDir, File file) throws IOException {
        final File canonicalRoot = rootDir.getCanonicalFile();
        final File canonicalFile = file.getCanonicalFile();
        if (!isWithinRoot(canonicalRoot, canonicalFile)) {
            throw new FileNotFoundException("File outside allowed root: " + file.getName());
        }
        final String rootPath = canonicalRoot.getPath();
        final String filePath = canonicalFile.getPath();
        if (filePath.equals(rootPath)) {
            return rootId + ":";
        }
        final String prefix = rootPath.endsWith(File.separator) ? rootPath : rootPath + File.separator;
        String rel = filePath.substring(prefix.length());
        if (File.separatorChar != '/') {
            rel = rel.replace(File.separatorChar, '/');
        }
        return rootId + ":" + rel;
    }

    private static String getParentDocumentId(String docId) {
        if (docId == null) {
            return null;
        }
        final int split = docId.indexOf(':');
        if (split <= 0) {
            return null;
        }
        final String rootId = docId.substring(0, split);
        final String rel = docId.substring(split + 1);
        if (rel.isEmpty()) {
            return rootId + ":";
        }
        final int lastSlash = rel.lastIndexOf('/');
        if (lastSlash < 0) {
            return rootId + ":";
        }
        return rootId + ":" + rel.substring(0, lastSlash);
    }

    private static boolean isRootDocumentId(String docId) {
        if (docId == null) {
            return false;
        }
        return (ROOT_ID_INTERNAL + ":").equals(docId)
                || (ROOT_ID_EXTERNAL + ":").equals(docId)
                || (ROOT_ID_CONTENT + ":").equals(docId)
                || (ROOT_ID_CACHE + ":").equals(docId);
    }

    private static boolean isWithinRoot(File canonicalRoot, File canonicalTarget) {
        final String rootPath = canonicalRoot.getPath();
        final String targetPath = canonicalTarget.getPath();
        if (targetPath.equals(rootPath)) {
            return true;
        }
        final String prefix = rootPath.endsWith(File.separator) ? rootPath : rootPath + File.separator;
        return targetPath.startsWith(prefix);
    }

    private static String sanitizeDisplayName(String displayName) throws FileNotFoundException {
        if (displayName == null) {
            throw new FileNotFoundException("Display name is null");
        }
        String name = displayName.trim();
        if (name.isEmpty() || ".".equals(name) || "..".equals(name)) {
            throw new FileNotFoundException("Invalid display name: " + displayName);
        }
        if (name.indexOf('/') >= 0 || name.indexOf('\\') >= 0 || name.indexOf('\0') >= 0) {
            throw new FileNotFoundException("Display name contains illegal path characters: " + displayName);
        }
        return name;
    }

    private static File resolveUniqueChild(File parent, String desiredName, boolean isDirectory) {
        File candidate = new File(parent, desiredName);
        if (!candidate.exists()) {
            return candidate;
        }

        String base = desiredName;
        String ext = "";
        if (!isDirectory) {
            final int dot = desiredName.lastIndexOf('.');
            if (dot > 0 && dot < desiredName.length() - 1) {
                base = desiredName.substring(0, dot);
                ext = desiredName.substring(dot);
            }
        }

        for (int i = 1; i < 10000; i++) {
            candidate = new File(parent, base + " (" + i + ")" + ext);
            if (!candidate.exists()) {
                return candidate;
            }
        }
        return new File(parent, base + "_" + System.currentTimeMillis() + ext);
    }

    private static boolean deleteRecursively(File target) {
        if (target == null || !target.exists()) {
            return false;
        }
        if (target.isDirectory() && !Files.isSymbolicLink(target.toPath())) {
            final File[] children = target.listFiles();
            if (children != null) {
                for (File child : children) {
                    if (!deleteRecursively(child)) {
                        return false;
                    }
                }
            }
        }
        return target.delete();
    }

    private static void copyRecursively(File source, File dest) throws IOException {
        if (Files.isSymbolicLink(source.toPath())) {
            throw new IOException("Refusing to copy symbolic link: " + source.getName());
        }
        if (source.isDirectory()) {
            if (!dest.exists() && !dest.mkdirs()) {
                throw new IOException("Failed to create directory: " + dest.getName());
            }
            final File[] children = source.listFiles();
            if (children != null) {
                for (File child : children) {
                    copyRecursively(child, new File(dest, child.getName()));
                }
            }
        } else {
            final byte[] buffer = new byte[COPY_BUFFER_SIZE];
            try (FileInputStream in = new FileInputStream(source);
                 FileOutputStream out = new FileOutputStream(dest)) {
                int read;
                while ((read = in.read(buffer)) != -1) {
                    out.write(buffer, 0, read);
                }
                out.flush();
            }
        }
    }

    private void notifyParentChanged(String parentDocId) {
        final Context context = getContext();
        if (context == null || parentDocId == null) {
            return;
        }
        final Uri uri = DocumentsContract.buildChildDocumentsUri(AUTHORITY, parentDocId);
        context.getContentResolver().notifyChange(uri, null);
    }

    private static void ensureDirExists(File dir) {
        if (!dir.exists()) {
            dir.mkdirs();
        }
    }

    private static String[] resolveRootProjection(String[] projection) {
        return projection != null ? projection : DEFAULT_ROOT_PROJECTION;
    }

    private static String[] resolveDocumentProjection(String[] projection) {
        return projection != null ? projection : DEFAULT_DOCUMENT_PROJECTION;
    }

    private static String getMimeType(File file) {
        final String name = file.getName();
        final int dot = name.lastIndexOf('.');
        if (dot >= 0 && dot < name.length() - 1) {
            final String ext = name.substring(dot + 1).toLowerCase(Locale.US);
            switch (ext) {
                case "lua":
                case "luau":
                case "toml":
                case "yaml":
                case "yml":
                case "ini":
                case "cfg":
                case "conf":
                case "log":
                case "txt":
                case "md":
                    return "text/plain";
                case "json":
                    return "application/json";
                case "rbxlx":
                case "rbxmx":
                case "xml":
                    return "application/xml";
                case "rbxl":
                case "rbxm":
                    return "application/octet-stream";
                default:
                    final String detected = MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext);
                    if (detected != null && !detected.isEmpty()) {
                        return detected;
                    }
                    break;
            }
        }
        return "application/octet-stream";
    }
}
