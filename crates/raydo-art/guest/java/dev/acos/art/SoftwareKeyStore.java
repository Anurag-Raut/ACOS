package dev.acos.art;

import android.os.IBinder;
import android.os.Parcel;
import android.security.KeyStoreParameter;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProtection;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;
import android.system.StructStat;
import android.util.Base64;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileDescriptor;
import java.io.FileInputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.math.BigInteger;
import java.security.AlgorithmParameters;
import java.security.InvalidAlgorithmParameterException;
import java.security.InvalidKeyException;
import java.security.InvalidParameterException;
import java.security.Key;
import java.security.KeyFactory;
import java.security.KeyFactorySpi;
import java.security.KeyPair;
import java.security.KeyPairGenerator;
import java.security.KeyPairGeneratorSpi;
import java.security.KeyStore;
import java.security.KeyStoreException;
import java.security.KeyStoreSpi;
import java.security.MessageDigest;
import java.security.PrivateKey;
import java.security.Provider;
import java.security.ProviderException;
import java.security.PublicKey;
import java.security.SecureRandom;
import java.security.Security;
import java.security.Signature;
import java.security.cert.Certificate;
import java.security.cert.CertificateFactory;
import java.security.spec.AlgorithmParameterSpec;
import java.security.spec.ECGenParameterSpec;
import java.security.spec.KeySpec;
import java.security.spec.PKCS8EncodedKeySpec;
import java.security.spec.X509EncodedKeySpec;
import java.util.Arrays;
import java.util.Collections;
import java.util.Date;
import java.util.Enumeration;
import java.util.LinkedHashMap;
import java.util.Properties;
import java.util.Vector;
import javax.crypto.Cipher;
import javax.crypto.CipherSpi;
import javax.crypto.KeyGeneratorSpi;
import javax.crypto.Mac;
import javax.crypto.MacSpi;
import javax.crypto.SecretKey;
import javax.crypto.SecretKeyFactory;
import javax.crypto.SecretKeyFactorySpi;
import javax.crypto.spec.GCMParameterSpec;
import javax.crypto.spec.IvParameterSpec;
import javax.crypto.spec.OAEPParameterSpec;
import javax.crypto.spec.PSource;
import javax.crypto.spec.SecretKeySpec;

/**
 * A software {@code AndroidKeyStore} provider for the Raydo ART guest.
 *
 * <p>On a device the provider is installed once by the zygote
 * ({@code com.android.internal.os.ZygoteInit.warmUpJcaProviders()}:
 * {@code AndroidKeyStoreProvider.install()}), so every app process inherits it.
 * Raydo starts {@code dalvikvm64} directly, not through the zygote, so
 * {@code Security.getProvider("AndroidKeyStore")} is empty and
 * {@code KeyStore.getInstance("AndroidKeyStore")} throws
 * {@code KeyStoreException: AndroidKeyStore not found}. That exception is what
 * killed {@code io.element.android.x} and {@code com.dot.gallery} in
 * {@code MainActivity.onCreate}/{@code Application.onCreate}.
 *
 * <p>What this installs is a <b>software</b> keystore whose bytes live only in
 * the session's private app-data directory
 * ({@code /data/app-data/<package>/raydo-keystore}). It is honest about its
 * security level by construction:
 *
 * <ul>
 *   <li>private/secret keys are {@link SoftwareKey} handles that are
 *       <b>opaque</b>, exactly like AOSP's {@code AndroidKeyStoreKey}:
 *       {@code getEncoded()} and {@code getFormat()} return {@code null}, so
 *       no other JCA provider can obtain the bytes and perform an operation
 *       this store refused. The material is reachable only inside this class,
 *       by alias, from the entry map. Public keys stay ordinary X.509 public
 *       keys (AOSP does the same);</li>
 *   <li>{@code KeyInfo} is answered with {@code securityLevel =
 *       SECURITY_LEVEL_SOFTWARE}, {@code origin}, key size, purposes,
 *       digests/paddings/block modes, validity window and alias, and
 *       {@code isInsideSecureHardware() == false}. Nothing claims hardware
 *       backing;</li>
 *   <li>requested key characteristics are <b>enforced at use</b>: a key
 *       generated for signing refuses encryption, an expired key refuses every
 *       operation, a not-yet-valid key refuses every operation, and a
 *       caller-supplied IV is refused when randomised encryption is required.
 *       The enforcement layer sits in a {@link GuardProvider} inserted at
 *       provider position 1 (the position AOSP gives
 *       {@code AndroidKeyStoreBCWorkaroundProvider}); it only inspects keys
 *       handed out by this store and delegates everything else unchanged;</li>
 *   <li>attestation is <b>refused explicitly</b>
 *       ({@code UNSUPPORTED_ATTESTATION: ...}) instead of returning a
 *       fabricated chain: a software key cannot make an attestation
 *       statement;</li>
 *   <li>requests that cannot be honoured (user authentication, StrongBox,
 *       unlocked-device-bound keys) are rejected with
 *       {@link InvalidAlgorithmParameterException}, never silently
 *       downgraded;</li>
 *   <li>the store file is mode 0600 and its directory 0700; a persistence
 *       failure propagates as {@link ProviderException}/ {@link
 *       KeyStoreException} instead of logging and pretending success;</li>
 *   <li>every session gets a fresh, private directory (the run root is deleted
 *       when the session ends), so keys never leave the sandbox and are never
 *       shared between sessions or apps. Raydo relaunches an app with an empty
 *       app-data directory, so a relaunch is a reset.</li>
 * </ul>
 *
 * <p>AOSP references for the behaviour reproduced here (API 34):
 * <ul>
 *   <li>{@code frameworks/base/keystore/java/android/security/keystore/AndroidKeyStoreProvider.java}
 *       — install position, {@code KeyFactory}/{@code SecretKeyFactory} SPI per
 *       algorithm, {@code getKeySpec(…, KeyInfo.class)};</li>
 *   <li>{@code …/AndroidKeyStoreSecretKeyFactorySpi.java} and
 *       {@code …/AndroidKeyStoreKeyFactorySpi.java} — the only supported key
 *       spec is {@code KeyInfo};</li>
 *   <li>{@code …/KeyInfo.java} — the 22-field constructor used by the SPIs
 *       (its exact descriptor was read out of this image's
 *       {@code framework/classes3.dex} with {@code dexdump});</li>
 *   <li>{@code …/KeyGenParameterSpec.java} — purposes/digests/paddings/modes,
 *       validity window, {@code randomizedEncryptionRequired}, attestation
 *       challenge;</li>
 *   <li>{@code system/security/keystore2} — purpose and validity checks happen
 *       per operation ({@code ErrorCode::KEY_EXPIRED},
 *       {@code ErrorCode::INCOMPATIBLE_PURPOSE}); the Java layer surfaces them
 *       as {@link android.security.keystore.KeyExpiredException} /
 *       {@link java.security.InvalidKeyException};</li>
 *   <li>{@code …/AndroidKeyStoreSpi.java} — generated asymmetric keys get a
 *       self-signed certificate, {@code setEntry} rejects protection parameters
 *       that are not {@code KeyStoreParameter}.</li>
 * </ul>
 */
public final class SoftwareKeyStore extends Provider {
    private static final long serialVersionUID = 1L;

    static final String NAME = "AndroidKeyStore";
    static final String DIAGNOSTIC_NAME = "RAYDOKeyStoreDiagnostic";
    private static final java.util.concurrent.atomic.AtomicBoolean DIAGNOSTIC_LOGGED =
            new java.util.concurrent.atomic.AtomicBoolean(false);
    /** Set by {@link #install(String)}; the session's private storage. */
    private static File sDir;
    private static File sDataDir;
    private static boolean sInstalled;
    private static boolean sOwnerResolved;
    private static boolean sMarkerPrinted;
    /** True while the omitted-default lightweight first-use provider is installed. */
    private static boolean sFirstUse;
    private static final Object sFirstUseLock = new Object();

    /** Immutable published owner state; replaced atomically as one volatile reference. */
    private static volatile OwnerState sOwner;

    private static final class OwnerState {
        final IBinder binder;
        final String pkg;

        OwnerState(IBinder binder, String pkg) {
            this.binder = binder;
            this.pkg = pkg;
        }
    }

    private SoftwareKeyStore() {
        super(NAME, 2.0, "Raydo session-private software keystore");
        put("KeyStore." + NAME, Store.class.getName());
        put("KeyGenerator.AES", AesKeyGen.class.getName());
        put("KeyGenerator.HmacSHA256", HmacSHA256KeyGen.class.getName());
        put("KeyGenerator.HmacSHA384", HmacSHA384KeyGen.class.getName());
        put("KeyGenerator.HmacSHA512", HmacSHA512KeyGen.class.getName());
        put("KeyGenerator.HmacSHA1", HmacSHA1KeyGen.class.getName());
        put("KeyPairGenerator.RSA", RsaKeyPairGen.class.getName());
        put("KeyPairGenerator.EC", EcKeyPairGen.class.getName());
        // AOSP installs one SecretKeyFactory/KeyFactory SPI per algorithm whose
        // only job is to answer KeyInfo for a key of this keystore.
        put("SecretKeyFactory.AES", SecretKeyInfoFactory.class.getName());
        put("SecretKeyFactory.HmacSHA256", HmacSHA256InfoFactory.class.getName());
        put("SecretKeyFactory.HmacSHA384", HmacSHA384InfoFactory.class.getName());
        put("SecretKeyFactory.HmacSHA512", HmacSHA512InfoFactory.class.getName());
        put("SecretKeyFactory.HmacSHA1", HmacSHA1InfoFactory.class.getName());
        put("KeyFactory.RSA", RsaKeyInfoFactory.class.getName());
        put("KeyFactory.EC", EcKeyInfoFactory.class.getName());
    }

    @Override
    public synchronized Provider.Service getService(String type, String algorithm) {
        Provider.Service service = super.getService(type, algorithm);
        if (service == null) {
            // Queries for unrelated JCA services must not trigger first use.
            return null;
        }
        if (sFirstUse) {
            activateFirstUse();
        } else {
            ensureOwnerResolved();
        }
        return service;
    }

    /**
     * Install the stable provider registration. Idempotent. No guest storage
     * directory is created: the owner must answer on first service use or the
     * operation fails closed.
     */
    public static synchronized void install(String dataDir) {
        if (sInstalled) return;
        sDataDir = new File(dataDir);
        sDir = null;
        sOwner = null;
        sOwnerResolved = false;
        sMarkerPrinted = false;
        sFirstUse = false;
        if (Security.getProvider(DIAGNOSTIC_NAME) != null) {
            Security.removeProvider(DIAGNOSTIC_NAME);
        }
        if (Security.getProvider(NAME) == null) {
            if (Security.addProvider(new SoftwareKeyStore()) == -1) {
                throw new ProviderException("Raydo keystore: cannot register provider");
            }
        }
        if (Security.getProvider(GuardProvider.PROVIDER_NAME) == null
                && Security.insertProviderAt(new GuardProvider(), 1) == -1) {
            throw new ProviderException("Raydo keystore: cannot register guard provider");
        }
        sInstalled = true;
    }

    private static String packageName() {
        String pkg = sDataDir == null ? null : sDataDir.getName();
        if (pkg == null || pkg.isEmpty() || ".".equals(pkg) || "..".equals(pkg)) {
            throw new ProviderException(
                    "Raydo keystore: cannot derive package name from " + sDataDir);
        }
        return pkg;
    }

    /**
     * Resolve the Session owner on first use, authenticate with OP_PING,
     * publish the retained Binder atomically and print the provider marker.
     * A missing owner fails closed; there is no guest-file fallback.
     */
    private static synchronized void ensureOwnerResolved() {
        if (sOwnerResolved) return;
        IBinder owner = findKeyOwnerBinder();
        if (owner == null) {
            throw new ProviderException(
                    "Raydo keystore: owner raydo.keystore is unavailable");
        }
        String pkg = packageName();
        pingOwner(owner, pkg, "real");
        sOwner = new OwnerState(owner, pkg);
        sDir = null;
        sOwnerResolved = true;
        if (!sMarkerPrinted) {
            sMarkerPrinted = true;
            System.out.println("RAYDOLAUNCH MARK keystore provider=software owner=session");
            System.out.flush();
        }
    }

    private static boolean pingOwner(IBinder owner, String pkg, String mode) {
        long startNs = System.nanoTime();
        long startEpochMs = System.currentTimeMillis();
        int pid = android.os.Process.myPid();
        Parcel data = Parcel.obtain();
        Parcel reply = Parcel.obtain();
        try {
            data.writeInterfaceToken(OWNER_DESCRIPTOR);
            data.writeString(pkg);
            if (!owner.transact(OP_PING, data, reply, 0)) {
                throw new ProviderException(
                        "Raydo keystore: owner ping transaction returned false");
            }
            reply.readException();
            int ok = reply.readInt();
            if (ok != 1) {
                throw new ProviderException("Raydo keystore: malformed owner ping reply");
            }
            long elapsedUs = (System.nanoTime() - startNs) / 1000L;
            System.out.println("RAYDOLAUNCH MARK keystore first-use-tx op=ping mode=" + mode
                    + " pid=" + pid + " start_ms=" + startEpochMs
                    + " first_use_tx_us=" + elapsedUs);
            System.out.flush();
            return true;
        } catch (ProviderException e) {
            throw e;
        } catch (Throwable t) {
            throw new ProviderException("Raydo keystore: owner ping failed", t);
        } finally {
            reply.recycle();
            data.recycle();
        }
    }

    private static synchronized boolean ownerMode() {
        ensureOwnerResolved();
        return true;
    }

    private static IBinder findKeyOwnerBinder() {
        try {
            Class<?> sm = Class.forName("android.os.ServiceManager");
            java.lang.reflect.Method get = sm.getDeclaredMethod("getService", String.class);
            get.setAccessible(true);
            Object binder = get.invoke(null, "raydo.keystore");
            return binder instanceof IBinder ? (IBinder) binder : null;
        } catch (Throwable t) {
            return null;
        }
    }

    /**
     * Install the default-off diagnostic hook when {@code security.keystore}
     * is not attached.
     *
     * <p>Does <b>not</b> register a provider named {@code "AndroidKeyStore"}, so
     * {@code Security.getProvider("AndroidKeyStore")} remains {@code null} and
     * {@code KeyStore.getInstance("AndroidKeyStore")} still throws
     * {@code KeyStoreException: AndroidKeyStore not found}. When an app
     * touches {@code KeyStore.getInstance("AndroidKeyStore")}, it emits a
     * single loud {@code W/RAYDOKeyStore} breadcrumb to logcat so callers who
     * catch the exception can still see the cause and attach call in
     * {@code raydo_logs}.
     */
    /**
     * Install the omitted-default lightweight first-use hook (K4).
     *
     * <p>Registers only a named {@code AndroidKeyStore} provider whose service
     * factories activate on the first real JCA use. Nothing else happens here:
     * no vault or legacy directory is created, no Binder lookup or transaction
     * runs, and no key material exists until the app asks for a real service.
     */
    public static synchronized void installFirstUse(String dataDir) {
        if (sInstalled) return;
        sDataDir = new File(dataDir);
        sDir = null;
        sOwner = null;
        sOwnerResolved = false;
        sMarkerPrinted = false;
        sFirstUse = true;
        if (Security.getProvider(DIAGNOSTIC_NAME) != null) {
            Security.removeProvider(DIAGNOSTIC_NAME);
        }
        if (Security.getProvider(NAME) == null) {
            if (Security.addProvider(new SoftwareKeyStore()) == -1) {
                throw new ProviderException("Raydo keystore: cannot register provider");
            }
        }
        if (Security.getProvider(GuardProvider.PROVIDER_NAME) == null
                && Security.insertProviderAt(new GuardProvider(), 1) == -1) {
            throw new ProviderException("Raydo keystore: cannot register guard provider");
        }
        sInstalled = true;
    }

    /**
     * First real use: send ONE authenticated OP_PING transaction, publish the
     * retained owner atomically inside the already-registered provider, and
     * clear the first-use flag. Provider registration never changes, so there
     * is no lookup race gap. Any failure fails closed: no guest app-data
     * fallback directory is created and no fake success is returned.
     */
    private static Provider activateFirstUse() {
        synchronized (sFirstUseLock) {
            if (!sFirstUse) {
                ensureOwnerResolved();
                Provider existing = Security.getProvider(NAME);
                if (existing instanceof SoftwareKeyStore) return existing;
                throw new ProviderException("Raydo keystore: first-use provider is inconsistent");
            }
            String pkg = packageName();
            IBinder owner = findKeyOwnerBinder();
            if (owner == null) {
                throw new ProviderException(
                        "Raydo keystore: first-use owner raydo.keystore is unavailable");
            }
            pingOwner(owner, pkg, "first-use");
            sOwner = new OwnerState(owner, pkg);
            sFirstUse = false;
            sOwnerResolved = true;
            sDir = null;
            if (!sMarkerPrinted) {
                sMarkerPrinted = true;
                System.out.println("RAYDOLAUNCH MARK keystore provider=software owner=session");
                System.out.flush();
            }
            Provider existing = Security.getProvider(NAME);
            if (!(existing instanceof SoftwareKeyStore)) {
                throw new ProviderException("Raydo keystore: registered provider is inconsistent");
            }
            return existing;
        }
    }

    public static synchronized void installDiagnosticOff() {
        if (Security.getProvider(NAME) != null || Security.getProvider(DIAGNOSTIC_NAME) != null) {
            return;
        }
        Security.addProvider(new DiagnosticOffProvider());
    }

    private static final class DiagnosticOffProvider extends Provider {
        private static final long serialVersionUID = 1L;
        public static final String PROVIDER_NAME = "AndroidKeyStoreBCWorkaround";

        DiagnosticOffProvider() {
            super(DIAGNOSTIC_NAME, 1.0, "Raydo AndroidKeyStore off-mode diagnostic");
            putService(new DiagnosticOffService(this));
        }
    }

    private static final class DiagnosticOffService extends Provider.Service {
        DiagnosticOffService(Provider provider) {
            super(provider, "KeyStore", NAME, Store.class.getName(), null, null);
        }

        @Override
        public Object newInstance(Object parameter) throws java.security.NoSuchAlgorithmException {
            if (DIAGNOSTIC_LOGGED.compareAndSet(false, true)) {
                String msg = "UNSUPPORTED_ANDROID_API: AndroidKeyStore is disabled "
                        + "(security.keystore module is off). Attach at launch with "
                        + "services: [{\"id\":\"security.keystore\",\"profile\":\"real\"}] "
                        + "for software-backed AndroidKeyStore "
                        + "(SECURITY_LEVEL_SOFTWARE; non-hardware-backed).";
                try {
                    android.util.Log.w("RAYDOKeyStore", msg);
                } catch (Throwable ignored) {
                }
                System.out.println("RAYDOLAUNCH WARN " + msg);
                System.out.println("RAYDOLAUNCH CAPABILITY_PROMPT security.keystore");
                System.out.flush();
            }
            throw new java.security.NoSuchAlgorithmException(
                    "AndroidKeyStore not found (security.keystore module is off; "
                            + "attach services: [{\"id\":\"security.keystore\",\"profile\":\"real\"}])");
        }
    }

    /**
     * What this provider is and is not, in one line per fact. Printed by the
     * probe's `fidelity` mode so the limits travel with the evidence.
     */
    static String describeLimits() {
        return "software-keystore compatibility; keys are exportable in-process; "
                + "no TEE, no StrongBox, no attestation, no user-auth binding";
    }

    private static synchronized File dir() {
        throw new ProviderException("Raydo keystore: legacy guest storage is disabled");
    }

    /**
     * {@code mkdir -p} + exact 0700, verified through a nofollow directory fd.
     * A keystore directory is owner-only and never a symlink.
     */
    private static void mkdirsPrivate(File dir) {
        File parent = dir.getParentFile();
        if (parent != null && !parent.exists()) {
            mkdirsPrivate(parent);
        }
        try {
            Os.mkdir(dir.getPath(), STORE_DIR_MODE);
        } catch (ErrnoException e) {
            if (e.errno != OsConstants.EEXIST) {
                throw new ProviderException(
                        "Raydo keystore: cannot create " + dir + ": " + e, e);
            }
        }
        FileDescriptor fd = null;
        try {
            fd = Os.open(dir.getPath(), OsConstants.O_RDONLY
                    | OsConstants.O_NOFOLLOW | OsConstants.O_CLOEXEC, 0);
            StructStat st = Os.fstat(fd);
            requireDirOwner(st, dir);
            Os.fchmod(fd, STORE_DIR_MODE);
            st = Os.fstat(fd);
            requireDirPrivate(st, dir, true);
        } catch (ErrnoException e) {
            throw new ProviderException(
                    "Raydo keystore: cannot secure directory " + dir + ": " + e, e);
        } finally {
            closeQuietly(fd);
        }
    }

    private static void requireDirOwner(StructStat st, File dir) {
        if ((st.st_mode & OsConstants.S_IFMT) != OsConstants.S_IFDIR) {
            throw new ProviderException(
                    "Raydo keystore: " + dir + " is not a directory (mode=0"
                            + Integer.toOctalString(st.st_mode) + ")");
        }
        if (st.st_uid != Os.geteuid()) {
            throw new ProviderException(
                    "Raydo keystore: " + dir + " is not owned by uid " + Os.geteuid());
        }
    }

    private static void requireDirPrivate(StructStat st, File dir, boolean exact) {
        requireDirOwner(st, dir);
        int mode = st.st_mode & 0777;
        if ((mode & (OsConstants.S_IRWXG | OsConstants.S_IRWXO)) != 0) {
            throw new ProviderException(
                    "Raydo keystore: " + dir + " has group/world permissions: 0"
                            + Integer.toOctalString(mode));
        }
        if (exact && mode != STORE_DIR_MODE) {
            throw new ProviderException(
                    "Raydo keystore: " + dir + " mode is 0"
                            + Integer.toOctalString(mode) + ", expected 0700");
        }
    }

    private static void validateDirNoFollow(File dir, boolean exact) {
        FileDescriptor fd = null;
        try {
            fd = Os.open(dir.getPath(), OsConstants.O_RDONLY
                    | OsConstants.O_NOFOLLOW | OsConstants.O_CLOEXEC, 0);
            requireDirPrivate(Os.fstat(fd), dir, exact);
        } catch (ErrnoException e) {
            throw new ProviderException(
                    "Raydo keystore: cannot validate directory " + dir + ": " + e, e);
        } finally {
            closeQuietly(fd);
        }
    }

    private static void closeQuietly(FileDescriptor fd) {
        if (fd == null) return;
        try {
            Os.close(fd);
        } catch (Throwable ignored) {
        }
    }

    // ---------------------------------------------------------------- entries

    /** One stored alias: a secret key, a key pair or a certificate. */
    private static final class Entry {
        String type; // "secret" | "private" | "certificate"
        String alias;
        long handleId;
        int generation;
        boolean ownerBacked;
        String alg = "";
        byte[] material = new byte[0];
        byte[] publicMaterial = new byte[0];
        byte[][] chain = new byte[0][];
        int keySize;
        int purposes;
        int origin = KeyPropertiesConstants.ORIGIN_GENERATED;
        /** 0 = unbounded (AOSP reports {@code null} for those). */
        long validStart;
        long validEndOrigination;
        long validEndConsumption;
        String[] blockModes = new String[0];
        String[] encPaddings = new String[0];
        String[] sigPaddings = new String[0];
        String[] digests = new String[0];
        boolean randomizedEncryptionRequired = true;
        long createdAt;
    }

    /**
     * {@code KeyProperties} values this provider uses. Declared locally because
     * the class is `@hide`-trimmed in `android.jar`; the values are the
     * documented public constants.
     */
    private static final class KeyPropertiesConstants {
        static final int PURPOSE_ENCRYPT = 1;
        static final int PURPOSE_DECRYPT = 2;
        static final int PURPOSE_SIGN = 4;
        static final int PURPOSE_VERIFY = 8;
        static final int PURPOSE_WRAP_KEY = 32;
        static final int PURPOSE_AGREE_KEY = 64;
        static final int PURPOSE_ATTEST_KEY = 128;
        static final int ORIGIN_GENERATED = 1;
        static final int ORIGIN_IMPORTED = 2;
        static final int SECURITY_LEVEL_SOFTWARE = 0;
        static final String DIGEST_SHA256 = "SHA-256";
        static final String DIGEST_SHA1 = "SHA-1";
        static final String BLOCK_MODE_CBC = "CBC";
        static final String BLOCK_MODE_ECB = "ECB";
        static final String BLOCK_MODE_CTR = "CTR";
        static final String BLOCK_MODE_GCM = "GCM";
        static final String PADDING_NONE = "NoPadding";
        static final String PADDING_PKCS7 = "PKCS7Padding";
        static final String PADDING_PKCS1 = "PKCS1Padding";
        static final String PADDING_OAEP = "OAEPPadding";
    }

    private static final String OWNER_DESCRIPTOR = "dev.raydo.keystore.IAcosKeyOwner";
    private static final int OP_GENERATE_SYMMETRIC = 5;
    private static final int OP_GENERATE_ASYMMETRIC = 6;
    private static final int OP_IMPORT_ENTRY = 7;
    private static final int OP_LOOKUP_ALIAS = 8;
    private static final int OP_GET_INFO = 9;
    private static final int OP_DELETE_ALIAS = 10;
    private static final int OP_LIST_ALIASES = 11;
    private static final int OP_CONTAINS_ALIAS = 12;
    private static final int OP_BEGIN = 13;
    private static final int OP_UPDATE_AAD = 14;
    private static final int OP_UPDATE = 15;
    private static final int OP_FINISH = 16;
    private static final int OP_ABORT = 17;
    private static final int OP_PING = 18;

    private static final int OP_KIND_CIPHER_ENCRYPT = 1;
    private static final int OP_KIND_CIPHER_DECRYPT = 2;
    private static final int OP_KIND_MAC = 3;
    private static final int OP_KIND_SIGN = 4;

    private static final int KS_OK = 0;
    private static final int KS_KEY_NOT_YET_VALID = 1;
    private static final int KS_KEY_EXPIRED = 2;
    private static final int KS_INCOMPATIBLE_PURPOSE = 3;
    private static final int KS_INCOMPATIBLE_ALGORITHM = 4;
    private static final int KS_INCOMPATIBLE_BLOCK_MODE = 5;
    private static final int KS_INCOMPATIBLE_PADDING = 6;
    private static final int KS_INCOMPATIBLE_DIGEST = 7;
    private static final int KS_CALLER_NONCE_PROHIBITED = 8;
    private static final int KS_INVALID_NONCE = 9;
    private static final int KS_AEAD_BAD_TAG = 10;
    private static final int KS_BAD_PADDING = 11;
    private static final int KS_ILLEGAL_BLOCK_SIZE = 12;
    private static final int KS_SIGNATURE_ERROR = 13;
    private static final int KS_INVALID_KEY = 14;
    private static final int KS_UNSUPPORTED = 15;

    private static final class OwnerOpResult {
        long opId;
        int status;
        String detail;
        byte[] data;
    }

    /**
     * Transact one operation-protocol request. Replies carry the owner's
     * status/refusal fields instead of a Binder exception so crypto failures
     * keep their exact JCA exception type in the guest.
     */
    private static OwnerOpResult ownerOpCall(int code, Parcel data) {
        Parcel reply = ownerTransact(code, data);
        try {
            OwnerOpResult result = new OwnerOpResult();
            result.opId = reply.readLong();
            result.status = reply.readInt();
            result.detail = reply.readString();
            byte[] payload = reply.createByteArray();
            result.data = payload == null ? new byte[0] : payload;
            return result;
        } finally {
            reply.recycle();
        }
    }

    private static OwnerOpResult ownerBegin(long handleId, int generation, int opKind,
            String transformation, byte[] iv, int tagLen) {
        return ownerBegin(handleId, generation, opKind, transformation, iv, tagLen,
                null, null, new byte[0]);
    }

    private static OwnerOpResult ownerBegin(long handleId, int generation, int opKind,
            String transformation, byte[] iv, int tagLen, String oaepDigest,
            String oaepMgfDigest, byte[] oaepLabel) {
        Parcel data = ownerNewParcel();
        data.writeLong(handleId);
        data.writeInt(generation);
        data.writeInt(opKind);
        data.writeString(transformation == null ? "" : transformation);
        data.writeByteArray(iv == null ? new byte[0] : iv);
        data.writeInt(tagLen);
        data.writeString(oaepDigest);
        data.writeString(oaepMgfDigest);
        data.writeByteArray(oaepLabel == null ? new byte[0] : oaepLabel);
        return ownerOpCall(OP_BEGIN, data);
    }

    private static String normalizeOaepDigestForWire(String digest)
            throws InvalidAlgorithmParameterException {
        if (digest == null) {
            throw new InvalidAlgorithmParameterException("OAEP digest is missing");
        }
        String upper = digest.toUpperCase(java.util.Locale.US);
        if ("SHA-1".equals(upper) || "SHA1".equals(upper)) return "SHA-1";
        if ("SHA-224".equals(upper) || "SHA224".equals(upper)) return "SHA-224";
        if ("SHA-256".equals(upper) || "SHA256".equals(upper)) return "SHA-256";
        if ("SHA-384".equals(upper) || "SHA384".equals(upper)) return "SHA-384";
        if ("SHA-512".equals(upper) || "SHA512".equals(upper)) return "SHA-512";
        throw new InvalidAlgorithmParameterException(
                "unsupported OAEP digest " + digest);
    }

    private static OwnerOpResult ownerUpdateAad(long opId, byte[] aad, int off, int len) {
        Parcel data = ownerNewParcel();
        data.writeLong(opId);
        data.writeByteArray(len == 0 ? new byte[0] : Arrays.copyOfRange(aad, off, off + len));
        return ownerOpCall(OP_UPDATE_AAD, data);
    }

    private static OwnerOpResult ownerUpdate(long opId, byte[] input, int off, int len) {
        Parcel data = ownerNewParcel();
        data.writeLong(opId);
        data.writeByteArray(len == 0 ? new byte[0] : Arrays.copyOfRange(input, off, off + len));
        return ownerOpCall(OP_UPDATE, data);
    }

    private static OwnerOpResult ownerFinish(long opId, byte[] input, int off, int len) {
        Parcel data = ownerNewParcel();
        data.writeLong(opId);
        data.writeByteArray(len == 0 || input == null
                ? new byte[0] : Arrays.copyOfRange(input, off, off + len));
        return ownerOpCall(OP_FINISH, data);
    }

    private static OwnerOpResult ownerAbort(long opId) {
        Parcel data = ownerNewParcel();
        data.writeLong(opId);
        return ownerOpCall(OP_ABORT, data);
    }

    /** Map an owner begin refusal status to the AOSP-shaped exception. */
    private static void throwOwnerBeginRefusal(OwnerOpResult result)
            throws InvalidKeyException, InvalidAlgorithmParameterException {
        String detail = result.detail == null ? "" : result.detail;
        switch (result.status) {
            case KS_KEY_NOT_YET_VALID:
                throw new android.security.keystore.KeyNotYetValidException();
            case KS_KEY_EXPIRED:
                throw new android.security.keystore.KeyExpiredException();
            case KS_CALLER_NONCE_PROHIBITED:
                throw new InvalidAlgorithmParameterException("Caller-provided IV not permitted");
            case KS_INVALID_NONCE:
                throw new InvalidAlgorithmParameterException("Invalid IV");
            case KS_INCOMPATIBLE_PURPOSE:
                throw invalidKeyException(KM_ERROR_INCOMPATIBLE_PURPOSE, detail);
            case KS_INCOMPATIBLE_ALGORITHM:
                throw invalidKeyException(KM_ERROR_INCOMPATIBLE_ALGORITHM, detail);
            case KS_INCOMPATIBLE_BLOCK_MODE:
                throw invalidKeyException(KM_ERROR_INCOMPATIBLE_BLOCK_MODE, detail);
            case KS_INCOMPATIBLE_PADDING:
                throw invalidKeyException(KM_ERROR_INCOMPATIBLE_PADDING_MODE, detail);
            case KS_INCOMPATIBLE_DIGEST:
                throw invalidKeyException(KM_ERROR_INCOMPATIBLE_DIGEST, detail);
            default:
                throw invalidKeyException(KM_ERROR_INCOMPATIBLE_ALGORITHM,
                        detail.isEmpty() ? "keystore operation refused" : detail);
        }
    }

    private static byte[] throwOwnerFinishStatus(OwnerOpResult result)
            throws java.security.SignatureException, javax.crypto.AEADBadTagException,
            javax.crypto.BadPaddingException, javax.crypto.IllegalBlockSizeException {
        String detail = result.detail == null || result.detail.isEmpty()
                ? "Keystore operation failed" : result.detail;
        switch (result.status) {
            case KS_AEAD_BAD_TAG:
                throw new javax.crypto.AEADBadTagException(detail);
            case KS_BAD_PADDING:
                throw new javax.crypto.BadPaddingException(detail);
            case KS_ILLEGAL_BLOCK_SIZE:
                throw new javax.crypto.IllegalBlockSizeException(detail);
            case KS_SIGNATURE_ERROR:
                throw new java.security.SignatureException(detail);
            case KS_KEY_EXPIRED:
                throw new java.security.SignatureException(detail);
            case KS_KEY_NOT_YET_VALID:
                throw new java.security.SignatureException(detail);
            default:
                throw new java.security.SignatureException(detail);
        }
    }

    private static final int ENTRY_SECRET = 1;
    private static final int ENTRY_PRIVATE = 2;
    private static final int ENTRY_CERTIFICATE = 3;

    private static final String STORE_FILE = "entries.properties";
    private static final String STORE_TMP_PREFIX = "entries.properties.tmp";
    private static final int STORE_FILE_MODE = 0600;
    private static final int STORE_DIR_MODE = 0700;
    private static long sTmpSequence;
    private static volatile String sPersistenceFault;

    // Static so every KeyStore instance a process creates sees the same store.
    private static final LinkedHashMap<String, Entry> ENTRIES = new LinkedHashMap<>();
    private static boolean sLoaded;

    /** Read-only mode query for the probe's fidelity branches. */
    public static synchronized boolean ownerModeForTest() {
        return ownerMode();
    }

    private static void checkInjectedFault(String point) throws java.io.IOException {
        // Fault injection moved to the Rust owner tests; no guest seam remains.
        throw new ProviderException("Raydo keystore: legacy guest storage is disabled");
    }

    // ----------------------------------------------------- session owner wire

    private static Parcel ownerNewParcel() {
        OwnerState owner = sOwner;
        if (owner == null) {
            throw new ProviderException("Raydo keystore: owner state is unavailable");
        }
        Parcel p = Parcel.obtain();
        p.writeInterfaceToken(OWNER_DESCRIPTOR);
        p.writeString(owner.pkg);
        return p;
    }

    private static Parcel ownerTransact(int code, Parcel data) {
        OwnerState owner = sOwner;
        Parcel reply = Parcel.obtain();
        try {
            if (owner == null) {
                throw new ProviderException("Raydo keystore: owner binder is unavailable");
            }
            if (!owner.binder.transact(code, data, reply, 0)) {
                throw new ProviderException(
                        "Raydo keystore: owner transact " + code + " returned false");
            }
            reply.readException();
            return reply;
        } catch (RuntimeException e) {
            reply.recycle();
            throw e;
        } catch (Throwable t) {
            reply.recycle();
            throw new ProviderException("Raydo keystore: owner transact failed", t);
        } finally {
            data.recycle();
        }
    }

    private static void ownerWriteList(Parcel p, String[] values) {
        p.writeStringArray(values == null ? new String[0] : values);
    }

    private static void ownerWriteSpec(Parcel p, String alias, String algorithm,
            SpecConstraints c) {
        p.writeString(alias);
        p.writeString(algorithm);
        p.writeInt(c.keySize);
        p.writeInt(c.purposes);
        ownerWriteList(p, c.blockModes);
        ownerWriteList(p, c.encPaddings);
        ownerWriteList(p, c.sigPaddings);
        ownerWriteList(p, c.digests);
        p.writeInt(c.randomizedEncryptionRequired ? 1 : 0);
        p.writeLong(c.validStart);
        p.writeLong(c.validEndOrigination);
        p.writeLong(c.validEndConsumption);
    }

    private static String[] ownerReadList(Parcel reply) {
        String[] values = reply.createStringArray();
        return values == null ? new String[0] : values;
    }

    private static Entry ownerReadInfo(Parcel reply) {
        Entry e = new Entry();
        e.ownerBacked = true;
        e.handleId = reply.readLong();
        e.generation = reply.readInt();
        int entryType = reply.readInt();
        if (entryType == ENTRY_SECRET) e.type = "secret";
        else if (entryType == ENTRY_PRIVATE) e.type = "private";
        else if (entryType == ENTRY_CERTIFICATE) e.type = "certificate";
        else e.type = "generic";
        int hasAlias = reply.readInt();
        e.alias = hasAlias != 0 ? reply.readString() : null;
        String alg = reply.readString();
        e.alg = alg == null ? "" : alg;
        e.keySize = reply.readInt();
        e.purposes = reply.readInt();
        e.origin = reply.readInt();
        e.validStart = reply.readLong();
        e.validEndOrigination = reply.readLong();
        e.validEndConsumption = reply.readLong();
        e.blockModes = ownerReadList(reply);
        e.encPaddings = ownerReadList(reply);
        e.sigPaddings = ownerReadList(reply);
        e.digests = ownerReadList(reply);
        e.randomizedEncryptionRequired = reply.readInt() != 0;
        e.createdAt = reply.readLong();
        byte[] pub = reply.createByteArray();
        e.publicMaterial = pub == null ? new byte[0] : pub;
        int chainCount = reply.readInt();
        if (chainCount < 0) {
            throw new ProviderException("Raydo keystore: owner returned a negative chain");
        }
        e.chain = new byte[chainCount][];
        for (int i = 0; i < chainCount; i++) {
            byte[] cert = reply.createByteArray();
            if (cert == null) {
                throw new ProviderException("Raydo keystore: owner returned a null certificate");
            }
            e.chain[i] = cert;
        }
        if ("certificate".equals(e.type)) {
            e.material = e.chain.length == 0 ? new byte[0] : e.chain[0].clone();
        }
        return e;
    }

    private static Entry ownerStored(int code, Parcel data) {
        Parcel reply = ownerTransact(code, data);
        try {
            return ownerReadInfo(reply);
        } finally {
            reply.recycle();
        }
    }

    private static Entry ownerGenerate(String alias, String algorithm, SpecConstraints c,
            int code) {
        if (alias == null || alias.isEmpty()) {
            throw new ProviderException("Raydo keystore: alias is empty");
        }
        Parcel data = ownerNewParcel();
        ownerWriteSpec(data, alias, algorithm, c);
        return ownerStored(code, data);
    }

    private static Entry ownerLookup(String alias) {
        if (alias == null || alias.isEmpty()) {
            throw new ProviderException("Raydo keystore: alias is empty");
        }
        Parcel data = ownerNewParcel();
        data.writeString(alias);
        Parcel reply = ownerTransact(OP_LOOKUP_ALIAS, data);
        try {
            int found = reply.readInt();
            if (found == 0) return null;
            return ownerReadInfo(reply);
        } finally {
            reply.recycle();
        }
    }

    private static Entry ownerGetInfo(long handleId, int generation) {
        Parcel data = ownerNewParcel();
        data.writeLong(handleId);
        data.writeInt(generation);
        Parcel reply = ownerTransact(OP_GET_INFO, data);
        try {
            return ownerReadInfo(reply);
        } finally {
            reply.recycle();
        }
    }

    private static boolean ownerDeleteAlias(String alias) {
        if (alias == null || alias.isEmpty()) {
            throw new ProviderException("Raydo keystore: alias is empty");
        }
        Parcel data = ownerNewParcel();
        data.writeString(alias);
        Parcel reply = ownerTransact(OP_DELETE_ALIAS, data);
        try {
            return reply.readInt() != 0;
        } finally {
            reply.recycle();
        }
    }

    private static boolean ownerContainsAlias(String alias) {
        if (alias == null || alias.isEmpty()) {
            throw new ProviderException("Raydo keystore: alias is empty");
        }
        Parcel data = ownerNewParcel();
        data.writeString(alias);
        Parcel reply = ownerTransact(OP_CONTAINS_ALIAS, data);
        try {
            return reply.readInt() != 0;
        } finally {
            reply.recycle();
        }
    }

    private static String[] ownerListAliases() {
        Parcel data = ownerNewParcel();
        Parcel reply = ownerTransact(OP_LIST_ALIASES, data);
        try {
            int count = reply.readInt();
            if (count < 0) {
                throw new ProviderException("Raydo keystore: owner returned a negative alias count");
            }
            String[] out = new String[count];
            for (int i = 0; i < count; i++) {
                out[i] = reply.readString();
            }
            return out;
        } finally {
            reply.recycle();
        }
    }

    private static Entry ownerImport(String alias, int entryType, String algorithm,
            int keySize, int purposes, String[] blockModes, String[] encPaddings,
            String[] sigPaddings, String[] digests, boolean randomized,
            long validStart, long validEndOrigination, long validEndConsumption,
            byte[] secret, byte[] publicMaterial, byte[][] chain) {
        if (alias == null || alias.isEmpty()) {
            throw new ProviderException("Raydo keystore: alias is empty");
        }
        Parcel data = ownerNewParcel();
        data.writeString(alias);
        data.writeInt(entryType);
        data.writeString(algorithm == null ? "" : algorithm);
        data.writeInt(keySize);
        data.writeInt(purposes);
        ownerWriteList(data, blockModes);
        ownerWriteList(data, encPaddings);
        ownerWriteList(data, sigPaddings);
        ownerWriteList(data, digests);
        data.writeInt(randomized ? 1 : 0);
        data.writeLong(validStart);
        data.writeLong(validEndOrigination);
        data.writeLong(validEndConsumption);
        data.writeByteArray(secret == null ? new byte[0] : secret);
        data.writeByteArray(publicMaterial == null ? new byte[0] : publicMaterial);
        byte[][] certs = chain == null ? new byte[0][] : chain;
        data.writeInt(certs.length);
        for (byte[] cert : certs) {
            data.writeByteArray(cert == null ? new byte[0] : cert);
        }
        return ownerStored(OP_IMPORT_ENTRY, data);
    }

    private static void ownerImportSecret(String alias, String algorithm, byte[] material,
            SpecConstraints c) {
        ownerImport(alias, ENTRY_SECRET, algorithm, material.length * 8, c.purposes,
                c.blockModes, c.encPaddings, c.sigPaddings, c.digests,
                c.randomizedEncryptionRequired, c.validStart, c.validEndOrigination,
                c.validEndConsumption, material, new byte[0], new byte[0][]);
    }

    private static void ownerImportPrivate(String alias, String algorithm, byte[] encoded,
            byte[] publicMaterial, byte[][] chainBytes, int keySize, SpecConstraints c) {
        ownerImport(alias, ENTRY_PRIVATE, algorithm, keySize, c.purposes,
                c.blockModes, c.encPaddings, c.sigPaddings, c.digests,
                c.randomizedEncryptionRequired, c.validStart, c.validEndOrigination,
                c.validEndConsumption, encoded, publicMaterial, chainBytes);
    }

    private static void ownerImportCertificate(String alias, byte[] certBytes) {
        ownerImport(alias, ENTRY_CERTIFICATE, "", 0, 0,
                new String[0], new String[0], new String[0], new String[0], true,
                0, 0, 0, new byte[0], new byte[0], new byte[][] {certBytes});
    }

    /**
     * Load the property file into temporary state, validate every entry, and
     * publish it only after the whole read succeeded. A failed read or a
     * malformed entry leaves {@code sLoaded} false and the previous entries
     * untouched so the next call retries from disk.
     */
    private static synchronized void ensureLoaded() {
        if (sLoaded) return;
        File d = dir();
        if (!d.exists()) {
            mkdirsPrivate(d);
        } else {
            validateDirNoFollow(d, true);
        }
        cleanupStaleTemps(d);
        LinkedHashMap<String, Entry> loaded = new LinkedHashMap<>();
        File f = new File(d, STORE_FILE);
        try {
            StructStat st = Os.lstat(f.getPath());
            if ((st.st_mode & OsConstants.S_IFMT) != OsConstants.S_IFREG) {
                throw new ProviderException(
                        "Raydo keystore: " + f + " is not a regular file"
                                + " (mode=0" + Integer.toOctalString(st.st_mode) + ")");
            }
            loaded = readEntries(f);
        } catch (ErrnoException e) {
            if (e.errno != OsConstants.ENOENT) {
                throw new ProviderException("Raydo keystore: cannot read " + f + ": " + e, e);
            }
        }
        publishEntries(loaded);
        sLoaded = true;
    }

    private static LinkedHashMap<String, Entry> readEntries(File f) {
        FileDescriptor fd = null;
        try {
            fd = Os.open(f.getPath(), OsConstants.O_RDONLY
                    | OsConstants.O_NOFOLLOW | OsConstants.O_CLOEXEC, 0);
            StructStat st = Os.fstat(fd);
            requireStoreFileStat(st, f);
            if (st.st_size <= 0) {
                throw new ProviderException("Raydo keystore: " + f + " is empty");
            }
            checkInjectedFault("read");
            Properties p = new Properties();
            FileInputStream in = new FileInputStream(fd);
            fd = null;
            try (InputStream stream = in) {
                try {
                    p.load(stream);
                } catch (Throwable t) {
                    throw new ProviderException(
                            "Raydo keystore: malformed store " + f + ": " + t, t);
                }
            }
            return parseEntries(p, f);
        } catch (ErrnoException e) {
            if (e.errno == OsConstants.ELOOP) {
                throw new ProviderException(
                        "Raydo keystore: refusing symlink " + f + ": " + e, e);
            }
            throw new ProviderException("Raydo keystore: cannot read " + f + ": " + e, e);
        } catch (ProviderException e) {
            throw e;
        } catch (Throwable t) {
            throw new ProviderException("Raydo keystore: cannot read " + f + ": " + t, t);
        } finally {
            closeQuietly(fd);
        }
    }

    private static void requireStoreFileStat(StructStat st, File f) {
        if ((st.st_mode & OsConstants.S_IFMT) != OsConstants.S_IFREG) {
            throw new ProviderException(
                    "Raydo keystore: " + f + " is not a regular file"
                            + " (mode=0" + Integer.toOctalString(st.st_mode) + ")");
        }
        if (st.st_uid != Os.geteuid()) {
            throw new ProviderException(
                    "Raydo keystore: " + f + " is not owned by uid " + Os.geteuid());
        }
        int mode = st.st_mode & 0777;
        if (mode != STORE_FILE_MODE) {
            throw new ProviderException(
                    "Raydo keystore: " + f + " mode is 0"
                            + Integer.toOctalString(mode) + ", expected 0600");
        }
    }

    private static LinkedHashMap<String, Entry> parseEntries(Properties p, File f) {
        LinkedHashMap<String, Entry> parsed = new LinkedHashMap<>();
        for (String k : p.stringPropertyNames()) {
            if (!k.endsWith(".type")) continue;
            String alias = k.substring(0, k.length() - ".type".length());
            if (alias.isEmpty()) {
                throw malformed(f, alias, "empty alias");
            }
            String type = p.getProperty(k);
            if (!"secret".equals(type) && !"private".equals(type)
                    && !"certificate".equals(type)) {
                throw malformed(f, alias, "invalid type " + type);
            }
            Entry e = new Entry();
            e.type = type;
            e.alg = requireProp(p, f, alias, "alg");
            e.material = decodeStrict(requireProp(p, f, alias, "material"), f, alias, "material");
            e.publicMaterial = decodeStrict(
                    requireProp(p, f, alias, "public"), f, alias, "public");
            e.keySize = parseStrictInt(
                    requireProp(p, f, alias, "keysize"), f, alias, "keysize");
            e.purposes = parseStrictInt(
                    requireProp(p, f, alias, "purposes"), f, alias, "purposes");
            e.origin = parseStrictInt(
                    requireProp(p, f, alias, "origin"), f, alias, "origin");
            e.validStart = parseStrictLong(
                    requireProp(p, f, alias, "validstart"), f, alias, "validstart");
            long legacyEnd = parseStrictLong(
                    requireProp(p, f, alias, "validend"), f, alias, "validend");
            String origEnd = p.getProperty(alias + ".origend");
            String consEnd = p.getProperty(alias + ".consend");
            e.validEndOrigination = origEnd != null
                    ? parseStrictLong(origEnd, f, alias, "origend") : legacyEnd;
            e.validEndConsumption = consEnd != null
                    ? parseStrictLong(consEnd, f, alias, "consend") : legacyEnd;
            e.blockModes = splitStrict(
                    requireProp(p, f, alias, "blockmodes"), f, alias, "blockmodes");
            e.encPaddings = splitStrict(
                    requireProp(p, f, alias, "encpaddings"), f, alias, "encpaddings");
            e.sigPaddings = splitStrict(
                    requireProp(p, f, alias, "sigpaddings"), f, alias, "sigpaddings");
            e.digests = splitStrict(
                    requireProp(p, f, alias, "digests"), f, alias, "digests");
            String randomized = requireProp(p, f, alias, "randomized");
            if (!"true".equals(randomized) && !"false".equals(randomized)) {
                throw malformed(f, alias, "randomized=" + randomized);
            }
            e.randomizedEncryptionRequired = "true".equals(randomized);
            e.createdAt = parseStrictLong(
                    requireProp(p, f, alias, "created"), f, alias, "created");
            if (e.keySize < 0 || e.purposes < 0 || e.origin < 0 || e.validStart < 0
                    || e.validEndOrigination < 0 || e.validEndConsumption < 0
                    || e.createdAt < 0) {
                throw malformed(f, alias, "negative numeric field");
            }
            String chain = requireProp(p, f, alias, "chain");
            if (!chain.isEmpty()) {
                String[] parts = chain.split(",", -1);
                e.chain = new byte[parts.length][];
                for (int i = 0; i < parts.length; i++) {
                    if (parts[i].isEmpty()) {
                        throw malformed(f, alias, "empty chain element");
                    }
                    e.chain[i] = decodeStrict(parts[i], f, alias, "chain");
                }
            }
            if ("secret".equals(type)) {
                if (e.material.length == 0) {
                    throw malformed(f, alias, "secret material is empty");
                }
                if (!"AES".equals(e.alg) && !isHmac(e.alg)) {
                    throw malformed(f, alias, "unsupported secret algorithm " + e.alg);
                }
                if (e.keySize == 0) {
                    throw malformed(f, alias, "secret keySize is zero");
                }
            } else if ("private".equals(type)) {
                if (e.material.length == 0 || e.publicMaterial.length == 0
                        || e.chain.length == 0) {
                    throw malformed(f, alias, "private entry is incomplete");
                }
                if (!"RSA".equals(e.alg) && !"EC".equals(e.alg)) {
                    throw malformed(f, alias, "unsupported private algorithm " + e.alg);
                }
                if (e.keySize == 0) {
                    throw malformed(f, alias, "private keySize is zero");
                }
            } else if (e.material.length == 0) {
                throw malformed(f, alias, "certificate material is empty");
            }
            parsed.put(alias, e);
        }
        return parsed;
    }

    private static String requireProp(Properties p, File f, String alias, String suffix) {
        String v = p.getProperty(alias + "." + suffix);
        if (v == null) throw malformed(f, alias, "missing " + suffix);
        return v;
    }

    private static ProviderException malformed(File f, String alias, String why) {
        return new ProviderException("Raydo keystore: malformed entry in " + f
                + (alias == null ? "" : " alias=" + alias) + ": " + why);
    }

    private static int parseStrictInt(String s, File f, String alias, String field) {
        try {
            return Integer.parseInt(s.trim());
        } catch (NumberFormatException e) {
            throw malformed(f, alias, "invalid " + field + "=" + s);
        }
    }

    private static long parseStrictLong(String s, File f, String alias, String field) {
        try {
            return Long.parseLong(s.trim());
        } catch (NumberFormatException e) {
            throw malformed(f, alias, "invalid " + field + "=" + s);
        }
    }

    private static String[] splitStrict(String s, File f, String alias, String field) {
        if (s.isEmpty()) return new String[0];
        String[] parts = s.split(",", -1);
        for (int i = 0; i < parts.length; i++) {
            if (parts[i].isEmpty()) {
                throw malformed(f, alias, "empty " + field + " element");
            }
        }
        return parts;
    }

    private static String join(String[] a) {
        if (a == null || a.length == 0) return "";
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < a.length; i++) {
            if (i > 0) sb.append(',');
            sb.append(a[i]);
        }
        return sb.toString();
    }

    private static byte[] decodeStrict(String s, File f, String alias, String field) {
        if (s.isEmpty()) return new byte[0];
        try {
            return java.util.Base64.getDecoder().decode(s);
        } catch (IllegalArgumentException e) {
            throw malformed(f, alias, "invalid base64 in " + field);
        }
    }

    private static String encode(byte[] b) {
        if (b == null || b.length == 0) return "";
        return Base64.encodeToString(b, Base64.NO_WRAP);
    }

    private static byte[] serializeEntries(LinkedHashMap<String, Entry> entries) {
        Properties p = new Properties();
        for (java.util.Map.Entry<String, Entry> me : entries.entrySet()) {
            String alias = me.getKey();
            Entry e = me.getValue();
            p.setProperty(alias + ".type", e.type);
            p.setProperty(alias + ".alg", e.alg);
            p.setProperty(alias + ".material", encode(e.material));
            p.setProperty(alias + ".public", encode(e.publicMaterial));
            p.setProperty(alias + ".keysize", Integer.toString(e.keySize));
            p.setProperty(alias + ".purposes", Integer.toString(e.purposes));
            p.setProperty(alias + ".origin", Integer.toString(e.origin));
            p.setProperty(alias + ".validstart", Long.toString(e.validStart));
            long legacyEnd = e.validEndOrigination;
            if (e.validEndConsumption > 0 && (legacyEnd == 0
                    || e.validEndConsumption < legacyEnd)) {
                legacyEnd = e.validEndConsumption;
            }
            p.setProperty(alias + ".validend", Long.toString(legacyEnd));
            p.setProperty(alias + ".origend", Long.toString(e.validEndOrigination));
            p.setProperty(alias + ".consend", Long.toString(e.validEndConsumption));
            p.setProperty(alias + ".blockmodes", join(e.blockModes));
            p.setProperty(alias + ".encpaddings", join(e.encPaddings));
            p.setProperty(alias + ".sigpaddings", join(e.sigPaddings));
            p.setProperty(alias + ".digests", join(e.digests));
            p.setProperty(alias + ".randomized", Boolean.toString(e.randomizedEncryptionRequired));
            p.setProperty(alias + ".created", Long.toString(e.createdAt));
            StringBuilder chain = new StringBuilder();
            for (int i = 0; i < e.chain.length; i++) {
                if (i > 0) chain.append(',');
                chain.append(encode(e.chain[i]));
            }
            p.setProperty(alias + ".chain", chain.toString());
        }
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        try (OutputStream out = bytes) {
            p.store(out, "Raydo session-private software keystore");
        } catch (Throwable t) {
            throw new ProviderException("Raydo keystore: cannot serialize store: " + t, t);
        }
        return bytes.toByteArray();
    }

    /**
     * Stage a complete new generation in a unique 0600 temporary file in the
     * same directory, fsync it, atomically replace the old file with rename,
     * fsync the directory and verify the result. No failure deletes or rewrites
     * the previous generation: the commit point is the single rename.
     */
    private static void persistEntries(LinkedHashMap<String, Entry> entries) {
        File d = dir();
        validateDirNoFollow(d, false);
        File f = new File(d, STORE_FILE);
        validateExistingTarget(f);
        cleanupStaleTemps(d);
        byte[] bytes = serializeEntries(entries);
        if (bytes.length == 0) {
            throw new ProviderException("Raydo keystore: refusing to write an empty store");
        }
        String name = STORE_TMP_PREFIX + "." + android.os.Process.myPid()
                + "." + (++sTmpSequence) + "." + System.nanoTime();
        File tmp = new File(d, name);
        FileDescriptor fd = null;
        boolean renamed = false;
        try {
            fd = Os.open(tmp.getPath(), OsConstants.O_WRONLY | OsConstants.O_CREAT
                    | OsConstants.O_EXCL | OsConstants.O_NOFOLLOW | OsConstants.O_CLOEXEC,
                    0600);
            Os.fchmod(fd, STORE_FILE_MODE);
            requireStoreFileStat(Os.fstat(fd), tmp);
            checkInjectedFault("write");
            writeAll(fd, bytes);
            checkInjectedFault("fsync");
            Os.fsync(fd);
            Os.close(fd);
            fd = null;
            verifyStoreFile(tmp, bytes.length, true);
            validateExistingTarget(f);
            checkInjectedFault("rename");
            Os.rename(tmp.getPath(), f.getPath());
            renamed = true;
            verifyStoreFile(f, bytes.length, false);
            fsyncDirectory(d);
            validateDirNoFollow(d, true);
        } catch (Throwable t) {
            closeQuietly(fd);
            if (!renamed) {
                removeQuietly(tmp);
            }
            if (t instanceof ProviderException) throw (ProviderException) t;
            throw new ProviderException("Raydo keystore: cannot write " + f + ": " + t, t);
        }
    }

    private static void validateExistingTarget(File f) {
        try {
            StructStat st = Os.lstat(f.getPath());
            requireStoreFileStat(st, f);
        } catch (ErrnoException e) {
            if (e.errno != OsConstants.ENOENT) {
                throw new ProviderException(
                        "Raydo keystore: cannot inspect " + f + ": " + e, e);
            }
        }
    }

    private static void verifyStoreFile(File f, int expectedSize, boolean exactSize) {
        FileDescriptor fd = null;
        try {
            fd = Os.open(f.getPath(), OsConstants.O_RDONLY
                    | OsConstants.O_NOFOLLOW | OsConstants.O_CLOEXEC, 0);
            StructStat st = Os.fstat(fd);
            requireStoreFileStat(st, f);
            if (st.st_size <= 0 || (exactSize && st.st_size != expectedSize)) {
                throw new ProviderException(
                        "Raydo keystore: " + f + " has size " + st.st_size
                                + ", expected " + expectedSize);
            }
        } catch (ErrnoException e) {
            throw new ProviderException(
                    "Raydo keystore: cannot verify " + f + ": " + e, e);
        } finally {
            closeQuietly(fd);
        }
    }

    private static void fsyncDirectory(File d) {
        FileDescriptor fd = null;
        try {
            fd = Os.open(d.getPath(), OsConstants.O_RDONLY
                    | OsConstants.O_NOFOLLOW | OsConstants.O_CLOEXEC, 0);
            requireDirPrivate(Os.fstat(fd), d, true);
            Os.fsync(fd);
        } catch (ErrnoException e) {
            throw new ProviderException(
                    "Raydo keystore: cannot fsync directory " + d + ": " + e, e);
        } finally {
            closeQuietly(fd);
        }
    }

    private static void writeAll(FileDescriptor fd, byte[] data)
            throws ErrnoException, java.io.InterruptedIOException {
        int off = 0;
        while (off < data.length) {
            int n = Os.write(fd, data, off, data.length - off);
            if (n <= 0) {
                throw new ProviderException("Raydo keystore: short store write");
            }
            off += n;
        }
    }

    private static void cleanupStaleTemps(File d) {
        File[] children = d.listFiles();
        if (children == null) return;
        for (File child : children) {
            if (!child.getName().startsWith(STORE_TMP_PREFIX)) continue;
            try {
                StructStat st = Os.lstat(child.getPath());
                int kind = st.st_mode & OsConstants.S_IFMT;
                if (kind == OsConstants.S_IFREG || kind == OsConstants.S_IFLNK) {
                    Os.remove(child.getPath());
                }
            } catch (ErrnoException e) {
                if (e.errno != OsConstants.ENOENT) {
                    throw new ProviderException(
                            "Raydo keystore: cannot clean stale temp " + child + ": " + e, e);
                }
            }
        }
    }

    private static void removeQuietly(File f) {
        try {
            Os.remove(f.getPath());
        } catch (ErrnoException e) {
            if (e.errno != OsConstants.ENOENT) {
                // Preserve the primary failure; the next load cleans stale temps.
            }
        }
    }

    private static void publishEntries(LinkedHashMap<String, Entry> entries) {
        ENTRIES.clear();
        ENTRIES.putAll(entries);
    }

    private static void commitEntries(LinkedHashMap<String, Entry> candidate) {
        persistEntries(candidate);
        publishEntries(candidate);
    }

    // ------------------------------------------------------------- key views

    /** A key handed out by this store: only its alias, never its material. */
    public static class SoftwareKey {
        final String alias;
        final boolean secret;
        /** The live entry identity this handle was created from. */
        final Entry entry;

        SoftwareKey(String alias, boolean secret, Entry entry) {
            this.alias = alias;
            this.secret = secret;
            this.entry = entry;
        }
    }

    /**
     * A secret key of this store. <b>Opaque</b> like AOSP's
     * {@code AndroidKeyStoreSecretKey}: {@code getEncoded()}/{@code getFormat()}
     * are {@code null}, so `javax.crypto.Cipher`'s delayed provider selection
     * cannot hand the key to Conscrypt/BouncyCastle and have them perform an
     * operation this store refused (the K5b finding). Our own SPI resolves the
     * material by alias ({@link #materialSecret}).
     */
    static final class StoreSecretKey extends SoftwareKey implements SecretKey {
        private final String algorithm;

        StoreSecretKey(String alias, String algorithm, Entry entry) {
            super(alias, true, entry);
            this.algorithm = algorithm == null || algorithm.isEmpty() ? "AES" : algorithm;
        }

        @Override
        public String getAlgorithm() {
            return algorithm;
        }

        @Override
        public String getFormat() {
            return null;
        }

        @Override
        public byte[] getEncoded() {
            return null;
        }
    }

    /** A private key of this store: opaque, see {@link StoreSecretKey}. */
    static final class StorePrivateKey extends SoftwareKey implements PrivateKey {
        private final String algorithm;

        StorePrivateKey(String alias, String algorithm, Entry entry) {
            super(alias, false, entry);
            this.algorithm = algorithm == null || algorithm.isEmpty() ? "RSA" : algorithm;
        }

        @Override
        public String getAlgorithm() {
            return algorithm;
        }

        @Override
        public String getFormat() {
            return null;
        }

        @Override
        public byte[] getEncoded() {
            return null;
        }
    }

    private static SecretKey asSecret(String alias, Entry e) {
        if (e == null || !"secret".equals(e.type)) return null;
        return new StoreSecretKey(alias, e.alg, e);
    }

    private static PrivateKey asPrivate(String alias, Entry e) {
        if (e == null || !"private".equals(e.type)) return null;
        return new StorePrivateKey(alias, e.alg, e);
    }

    /**
     * The entry behind a key this store handed out, if it is still live
     * (same alias and same entry identity). Owned keys are bound to the entry
     * they were loaded from so alias replacement or deletion invalidates old
     * handles with {@code KeyPermanentlyInvalidatedException}.
     */
    private static Entry entryOf(Key key) {
        if (!(key instanceof SoftwareKey)) return null;
        SoftwareKey k = (SoftwareKey) key;
        if (k.entry != null && k.entry.ownerBacked) {
            if (!ownerMode()) return null;
            try {
                return ownerGetInfo(k.entry.handleId, k.entry.generation);
            } catch (Throwable t) {
                return null;
            }
        }
        synchronized (SoftwareKeyStore.class) {
            ensureLoaded();
            Entry cur = ENTRIES.get(k.alias);
            return cur == k.entry ? cur : null;
        }
    }

    /** True when the key was produced by this store, live or stale. */
    private static boolean isOwnKey(Key key) {
        return key instanceof SoftwareKey;
    }

    // ------------------------------------------------------ key material (ours)

    /**
     * The real JCA secret key behind a store key. <b>Only</b> for the SPIs of
     * this provider ({@code GuardCipher}/{@code GuardMac}/{@code
     * GuardSignature}): the material never leaves the process through the
     * {@link Key} interface, which is what keeps a refused operation refused.
     */
    static SecretKey materialSecret(Key key) throws InvalidKeyException {
        Entry e = entryOf(key);
        if (e == null || !"secret".equals(e.type)) return null;
        if (e.ownerBacked) {
            throw new InvalidKeyException("Keystore operation failed: owner-backed key "
                    + "operations are not available until K2C");
        }
        return new SecretKeySpec(e.material, e.alg.length() > 0 ? e.alg : "AES");
    }

    /** The real JCA private key behind a store key; see {@link #materialSecret}. */
    static PrivateKey materialPrivate(Key key) throws InvalidKeyException {
        Entry e = entryOf(key);
        if (e == null || !"private".equals(e.type)) return null;
        if (e.ownerBacked) {
            throw new InvalidKeyException("Keystore operation failed: owner-backed key "
                    + "operations are not available until K2C");
        }
        try {
            KeyFactory kf = KeyFactory.getInstance(e.alg.length() > 0 ? e.alg : "RSA");
            return kf.generatePrivate(new PKCS8EncodedKeySpec(e.material));
        } catch (Exception ex) {
            throw new InvalidKeyException("Keystore operation failed", ex);
        }
    }

    private static PublicKey asPublic(Entry e) throws Exception {
        if (e == null || e.publicMaterial.length == 0) return null;
        KeyFactory kf = KeyFactory.getInstance(e.alg.length() > 0 ? e.alg : "RSA");
        return kf.generatePublic(new X509EncodedKeySpec(e.publicMaterial));
    }

    private static Certificate[] asChain(Entry e) {
        if (e == null || e.chain.length == 0) return null;
        try {
            CertificateFactory cf = CertificateFactory.getInstance("X.509");
            Certificate[] out = new Certificate[e.chain.length];
            for (int i = 0; i < e.chain.length; i++) {
                out[i] = cf.generateCertificate(new java.io.ByteArrayInputStream(e.chain[i]));
            }
            return out;
        } catch (Throwable t) {
            return null;
        }
    }

    /** The entry behind a key this store handed out (or {@code null}). */

    // ----------------------------------------------------------- spec checks

    /**
     * The requested key constraints, extracted from a KeyGenParameterSpec or a
     * KeyProtection and validated against what this software store can honour.
     */
    private static final class SpecConstraints {
        String algorithm;
        int keySize = -1;
        int purposes;
        String[] blockModes = new String[0];
        String[] encPaddings = new String[0];
        String[] sigPaddings = new String[0];
        String[] digests = new String[0];
        boolean digestsSpecified;
        boolean randomizedEncryptionRequired = true;
        long validStart;
        long validEndOrigination;
        long validEndConsumption;
        boolean userAuthRequired;
        boolean userConfirmationRequired;
        boolean userPresenceRequired;
        boolean validWhileOnBody;
        boolean invalidatedByBiometricEnrollment = true;
        boolean unlockedDeviceRequired;
        boolean strongBoxBacked;
        int userAuthType = 2; // KeyProperties.AUTH_BIOMETRIC_STRONG
        int userAuthValiditySeconds;
        long boundUserId;
        boolean criticalToDeviceEncryption;
        boolean rollbackResistant;
        int maxUsageCount = -1; // KeyProperties.UNRESTRICTED_USAGE_COUNT
        byte[] attestationChallenge;
        String attestKeyAlias;
        boolean devicePropertiesAttestation;
        int[] attestationIds = new int[0];
        boolean uniqueIdIncluded;
        boolean mgf1Specified;
        AlgorithmParameterSpec algParamSpec;
    }

    private static SpecConstraints fromSpec(KeyGenParameterSpec spec, String algorithm)
            throws InvalidAlgorithmParameterException {
        SpecConstraints c = new SpecConstraints();
        c.algorithm = algorithm;
        String alias = spec.getKeystoreAlias();
        if (alias == null || alias.isEmpty()) {
            throw new InvalidAlgorithmParameterException("AndroidKeyStore needs an alias");
        }
        c.keySize = spec.getKeySize();
        c.purposes = spec.getPurposes();
        c.blockModes = spec.getBlockModes();
        c.encPaddings = spec.getEncryptionPaddings();
        c.sigPaddings = spec.getSignaturePaddings();
        c.digestsSpecified = spec.isDigestsSpecified();
        c.digests = c.digestsSpecified ? spec.getDigests() : new String[0];
        c.randomizedEncryptionRequired = spec.isRandomizedEncryptionRequired();
        c.userAuthRequired = spec.isUserAuthenticationRequired();
        c.userConfirmationRequired = spec.isUserConfirmationRequired();
        c.userAuthType = spec.getUserAuthenticationType();
        c.userAuthValiditySeconds = spec.getUserAuthenticationValidityDurationSeconds();
        c.userPresenceRequired = spec.isUserPresenceRequired();
        c.validWhileOnBody = spec.isUserAuthenticationValidWhileOnBody();
        c.invalidatedByBiometricEnrollment = spec.isInvalidatedByBiometricEnrollment();
        c.unlockedDeviceRequired = spec.isUnlockedDeviceRequired();
        c.strongBoxBacked = spec.isStrongBoxBacked();
        c.maxUsageCount = spec.getMaxUsageCount();
        c.attestationChallenge = spec.getAttestationChallenge();
        c.attestKeyAlias = spec.getAttestKeyAlias();
        c.devicePropertiesAttestation = spec.isDevicePropertiesAttestationIncluded();
        Object attIds = hiddenGetter(spec, "getAttestationIds");
        if (attIds instanceof int[]) c.attestationIds = (int[]) attIds;
        Object unique = hiddenGetter(spec, "isUniqueIdIncluded");
        c.uniqueIdIncluded = Boolean.TRUE.equals(unique);
        Object bound = hiddenGetter(spec, "getBoundToSpecificSecureUserId");
        if (bound instanceof Long) c.boundUserId = (Long) bound;
        Object critical = hiddenGetter(spec, "isCriticalToDeviceEncryption");
        c.criticalToDeviceEncryption = Boolean.TRUE.equals(critical);
        Object mgf = hiddenGetterOptional(spec, "isMgf1DigestsSpecified");
        c.mgf1Specified = Boolean.TRUE.equals(mgf);
        Date start = spec.getKeyValidityStart();
        Date orig = spec.getKeyValidityForOriginationEnd();
        Date cons = spec.getKeyValidityForConsumptionEnd();
        c.validStart = start != null ? start.getTime() : 0;
        c.validEndOrigination = orig != null ? orig.getTime() : 0;
        c.validEndConsumption = cons != null ? cons.getTime() : 0;
        c.algParamSpec = spec.getAlgorithmParameterSpec();
        return c;
    }

    private static SpecConstraints fromProtection(KeyProtection p, String algorithm)
            throws InvalidAlgorithmParameterException {
        SpecConstraints c = new SpecConstraints();
        c.algorithm = algorithm;
        c.purposes = p.getPurposes();
        c.blockModes = p.getBlockModes();
        c.encPaddings = p.getEncryptionPaddings();
        c.sigPaddings = p.getSignaturePaddings();
        c.digestsSpecified = p.isDigestsSpecified();
        c.digests = c.digestsSpecified ? p.getDigests() : new String[0];
        c.randomizedEncryptionRequired = p.isRandomizedEncryptionRequired();
        c.userAuthRequired = p.isUserAuthenticationRequired();
        c.userConfirmationRequired = p.isUserConfirmationRequired();
        c.userAuthType = p.getUserAuthenticationType();
        c.userAuthValiditySeconds = p.getUserAuthenticationValidityDurationSeconds();
        c.userPresenceRequired = p.isUserPresenceRequired();
        c.validWhileOnBody = p.isUserAuthenticationValidWhileOnBody();
        c.invalidatedByBiometricEnrollment = p.isInvalidatedByBiometricEnrollment();
        c.unlockedDeviceRequired = p.isUnlockedDeviceRequired();
        c.maxUsageCount = p.getMaxUsageCount();
        Object strong = hiddenGetter(p, "isStrongBoxBacked");
        c.strongBoxBacked = Boolean.TRUE.equals(strong);
        Object bound = hiddenGetter(p, "getBoundToSpecificSecureUserId");
        if (bound instanceof Long) c.boundUserId = (Long) bound;
        Object critical = hiddenGetter(p, "isCriticalToDeviceEncryption");
        c.criticalToDeviceEncryption = Boolean.TRUE.equals(critical);
        Object rollback = hiddenGetter(p, "isRollbackResistant");
        c.rollbackResistant = Boolean.TRUE.equals(rollback);
        Object mgf = hiddenGetterOptional(p, "isMgf1DigestsSpecified");
        c.mgf1Specified = Boolean.TRUE.equals(mgf);
        Date start = p.getKeyValidityStart();
        Date orig = p.getKeyValidityForOriginationEnd();
        Date cons = p.getKeyValidityForConsumptionEnd();
        c.validStart = start != null ? start.getTime() : 0;
        c.validEndOrigination = orig != null ? orig.getTime() : 0;
        c.validEndConsumption = cons != null ? cons.getTime() : 0;
        return c;
    }

    /** Read an @hide getter from KeyGenParameterSpec / KeyProtection (fail closed). */
    private static Object hiddenGetter(Object target, String name) {
        try {
            java.lang.reflect.Method m = target.getClass().getMethod(name);
            m.setAccessible(true);
            return m.invoke(target);
        } catch (java.lang.reflect.InvocationTargetException e) {
            Throwable cause = e.getCause() != null ? e.getCause() : e;
            throw new ProviderException("Raydo keystore: cannot read "
                    + target.getClass().getSimpleName() + "." + name + ": " + cause, cause);
        } catch (Throwable t) {
            throw new ProviderException("Raydo keystore: cannot read "
                    + target.getClass().getSimpleName() + "." + name + ": " + t, t);
        }
    }

    /** Read an optional @hide getter; a missing method means unset, not unsafe. */
    private static Object hiddenGetterOptional(Object target, String name) {
        try {
            java.lang.reflect.Method m = target.getClass().getMethod(name);
            m.setAccessible(true);
            return m.invoke(target);
        } catch (java.lang.reflect.InvocationTargetException e) {
            Throwable cause = e.getCause() != null ? e.getCause() : e;
            if (cause instanceof IllegalStateException) return null;
            throw new ProviderException("Raydo keystore: cannot read "
                    + target.getClass().getSimpleName() + "." + name + ": " + cause, cause);
        } catch (NoSuchMethodException e) {
            return null;
        } catch (Throwable t) {
            throw new ProviderException("Raydo keystore: cannot read "
                    + target.getClass().getSimpleName() + "." + name + ": " + t, t);
        }
    }

    private static int allowedPurposes(String algorithm) {
        if ("RSA".equals(algorithm)) {
            return KeyPropertiesConstants.PURPOSE_ENCRYPT | KeyPropertiesConstants.PURPOSE_DECRYPT
                    | KeyPropertiesConstants.PURPOSE_SIGN | KeyPropertiesConstants.PURPOSE_VERIFY
                    | KeyPropertiesConstants.PURPOSE_WRAP_KEY;
        }
        if ("EC".equals(algorithm)) {
            return KeyPropertiesConstants.PURPOSE_SIGN | KeyPropertiesConstants.PURPOSE_VERIFY
                    | KeyPropertiesConstants.PURPOSE_AGREE_KEY;
        }
        if (isHmac(algorithm)) {
            return KeyPropertiesConstants.PURPOSE_SIGN | KeyPropertiesConstants.PURPOSE_VERIFY;
        }
        return KeyPropertiesConstants.PURPOSE_ENCRYPT | KeyPropertiesConstants.PURPOSE_DECRYPT
                | KeyPropertiesConstants.PURPOSE_WRAP_KEY;
    }

    private static boolean isKnownAlgorithm(String algorithm) {
        return "AES".equals(algorithm) || "RSA".equals(algorithm) || "EC".equals(algorithm)
                || isHmac(algorithm);
    }

    private static boolean isHmac(String algorithm) {
        return "HmacSHA1".equals(algorithm) || "HmacSHA256".equals(algorithm)
                || "HmacSHA384".equals(algorithm) || "HmacSHA512".equals(algorithm);
    }

    private static String impliedHmacDigest(String algorithm) {
        if ("HmacSHA1".equals(algorithm)) return "SHA-1";
        if ("HmacSHA256".equals(algorithm)) return "SHA-256";
        if ("HmacSHA384".equals(algorithm)) return "SHA-384";
        if ("HmacSHA512".equals(algorithm)) return "SHA-512";
        return null;
    }

    private static int hmacDefaultSize(String algorithm) {
        if ("HmacSHA1".equals(algorithm)) return 160;
        if ("HmacSHA384".equals(algorithm)) return 384;
        if ("HmacSHA512".equals(algorithm)) return 512;
        return 256;
    }

    private static String canonicalDigest(String digest) throws InvalidAlgorithmParameterException {
        if (digest == null) throw new InvalidAlgorithmParameterException("Digest is null");
        String d = digest.trim();
        if ("SHA-1".equalsIgnoreCase(d) || "SHA1".equalsIgnoreCase(d)) return "SHA-1";
        if ("SHA-224".equalsIgnoreCase(d) || "SHA224".equalsIgnoreCase(d)) return "SHA-224";
        if ("SHA-256".equalsIgnoreCase(d) || "SHA256".equalsIgnoreCase(d)) return "SHA-256";
        if ("SHA-384".equalsIgnoreCase(d) || "SHA384".equalsIgnoreCase(d)) return "SHA-384";
        if ("SHA-512".equalsIgnoreCase(d) || "SHA512".equalsIgnoreCase(d)) return "SHA-512";
        if ("MD5".equalsIgnoreCase(d)) return "MD5";
        if ("NONE".equalsIgnoreCase(d)) return "NONE";
        throw new InvalidAlgorithmParameterException("Unsupported digest: " + digest);
    }

    private static String canonicalBlockMode(String mode) throws InvalidAlgorithmParameterException {
        if ("GCM".equalsIgnoreCase(mode)) return KeyPropertiesConstants.BLOCK_MODE_GCM;
        if ("CBC".equalsIgnoreCase(mode)) return KeyPropertiesConstants.BLOCK_MODE_CBC;
        if ("CTR".equalsIgnoreCase(mode)) return KeyPropertiesConstants.BLOCK_MODE_CTR;
        if ("ECB".equalsIgnoreCase(mode)) return KeyPropertiesConstants.BLOCK_MODE_ECB;
        throw new InvalidAlgorithmParameterException("Unsupported block mode: " + mode);
    }

    private static String canonicalEncPadding(String padding)
            throws InvalidAlgorithmParameterException {
        if ("NoPadding".equalsIgnoreCase(padding)) return KeyPropertiesConstants.PADDING_NONE;
        if ("PKCS5Padding".equalsIgnoreCase(padding)
                || "PKCS7Padding".equalsIgnoreCase(padding)) {
            return KeyPropertiesConstants.PADDING_PKCS7;
        }
        if ("PKCS1Padding".equalsIgnoreCase(padding)) {
            return KeyPropertiesConstants.PADDING_PKCS1;
        }
        if ("OAEPPadding".equalsIgnoreCase(padding)) return KeyPropertiesConstants.PADDING_OAEP;
        throw new InvalidAlgorithmParameterException("Unsupported encryption padding: " + padding);
    }

    private static String canonicalSigPadding(String padding)
            throws InvalidAlgorithmParameterException {
        if ("PKCS1".equalsIgnoreCase(padding)) return "PKCS1";
        if ("PSS".equalsIgnoreCase(padding)) return "PSS";
        throw new InvalidAlgorithmParameterException("Unsupported signature padding: " + padding);
    }

    private static String[] canonicalList(String[] values, int kind)
            throws InvalidAlgorithmParameterException {
        if (values == null) return new String[0];
        String[] out = new String[values.length];
        for (int i = 0; i < values.length; i++) {
            String v = values[i];
            if (v == null) throw new InvalidAlgorithmParameterException("Null characteristic");
            if (kind == 0) out[i] = canonicalBlockMode(v);
            else if (kind == 1) out[i] = canonicalEncPadding(v);
            else if (kind == 2) out[i] = canonicalSigPadding(v);
            else out[i] = canonicalDigest(v);
        }
        return out;
    }

    private static boolean containsIgnoreCase(String[] list, String want) {
        if (list == null) return false;
        for (String s : list) {
            if (s != null && s.equalsIgnoreCase(want)) return true;
        }
        return false;
    }

    /** Validate every requested characteristic; throw IAPE on anything not honoured. */
    private static void validateConstraints(SpecConstraints c)
            throws InvalidAlgorithmParameterException {
        if (!isKnownAlgorithm(c.algorithm)) {
            throw new InvalidAlgorithmParameterException(
                    "Unsupported key algorithm: " + c.algorithm);
        }
        if (c.strongBoxBacked) {
            throw new InvalidAlgorithmParameterException(
                    "Raydo software keystore has no StrongBox");
        }
        if (c.attestationChallenge != null || c.attestKeyAlias != null
                || c.devicePropertiesAttestation
                || (c.attestationIds != null && c.attestationIds.length > 0)
                || c.uniqueIdIncluded
                || (c.purposes & KeyPropertiesConstants.PURPOSE_ATTEST_KEY) != 0) {
            throw new InvalidAlgorithmParameterException(
                    "UNSUPPORTED_ATTESTATION: the Raydo software keystore has no "
                            + "attestation-capable keymaster; refusing to fabricate a chain");
        }
        if (c.userAuthRequired || c.userConfirmationRequired || c.userPresenceRequired
                || c.validWhileOnBody || c.unlockedDeviceRequired
                || c.userAuthValiditySeconds != 0
                || c.userAuthType != 2 // KeyProperties.AUTH_BIOMETRIC_STRONG
                || !c.invalidatedByBiometricEnrollment
                || c.boundUserId != 0) {
            throw new InvalidAlgorithmParameterException(
                    "Raydo software keystore cannot enforce user authentication, "
                            + "biometric, unlocked-device, or user-bound key requirements");
        }
        if (c.criticalToDeviceEncryption || c.rollbackResistant) {
            throw new InvalidAlgorithmParameterException(
                    "Raydo software keystore cannot enforce device-encryption or "
                            + "rollback-resistance constraints");
        }
        if (c.maxUsageCount != -1) {
            throw new InvalidAlgorithmParameterException(
                    "Raydo software keystore cannot enforce limited-use key constraints "
                            + "(maxUsageCount=" + c.maxUsageCount + ")");
        }
        if (c.mgf1Specified) {
            throw new InvalidAlgorithmParameterException(
                    "Raydo software keystore does not enforce MGF1 digest constraints");
        }
        if (c.purposes == 0) {
            throw new InvalidAlgorithmParameterException(
                    "At least one purpose must be specified for a key");
        }
        int unsupported = c.purposes & ~allowedPurposes(c.algorithm);
        if (unsupported != 0) {
            throw new InvalidAlgorithmParameterException(
                    "Unsupported purposes 0x" + Integer.toHexString(unsupported)
                            + " for algorithm " + c.algorithm);
        }
        if (c.validStart > 0) {
            if (c.validEndOrigination > 0 && c.validEndOrigination < c.validStart) {
                throw new InvalidAlgorithmParameterException(
                        "Key validity end is before its start");
            }
            if (c.validEndConsumption > 0 && c.validEndConsumption < c.validStart) {
                throw new InvalidAlgorithmParameterException(
                        "Key validity end is before its start");
            }
        }
        c.blockModes = canonicalList(c.blockModes, 0);
        c.encPaddings = canonicalList(c.encPaddings, 1);
        c.sigPaddings = canonicalList(c.sigPaddings, 2);
        c.digests = canonicalList(c.digests, 3);

        boolean aes = "AES".equals(c.algorithm);
        boolean rsa = "RSA".equals(c.algorithm);
        boolean ec = "EC".equals(c.algorithm);
        boolean hmac = isHmac(c.algorithm);

        if (aes) {
            if (c.sigPaddings.length > 0) {
                throw new InvalidAlgorithmParameterException(
                        "Signature paddings not supported for symmetric key algorithms");
            }
            for (String mode : c.blockModes) {
                if (!"GCM".equals(mode) && !"CBC".equals(mode) && !"CTR".equals(mode)
                        && !"ECB".equals(mode)) {
                    throw new InvalidAlgorithmParameterException(
                            "Unsupported block mode: " + mode + " for AES");
                }
            }
            for (String pad : c.encPaddings) {
                if (!KeyPropertiesConstants.PADDING_NONE.equals(pad)
                        && !KeyPropertiesConstants.PADDING_PKCS7.equals(pad)) {
                    throw new InvalidAlgorithmParameterException(
                            "Unsupported encryption padding: " + pad + " for AES");
                }
            }
            if (c.keySize == 0 || (c.keySize > 0 && c.keySize != 128
                    && c.keySize != 192 && c.keySize != 256)) {
                throw new InvalidAlgorithmParameterException(
                        "Unsupported key size: " + c.keySize
                                + ". Supported: 128, 192, 256.");
            }
            if (c.keySize < 0) c.keySize = 128;
        } else if (hmac) {
            if (c.sigPaddings.length > 0 || c.encPaddings.length > 0
                    || c.blockModes.length > 0) {
                throw new InvalidAlgorithmParameterException(
                        "Block modes and paddings are not supported for HMAC keys");
            }
            if (c.keySize == 0 || (c.keySize > 0 && (c.keySize < 64 || c.keySize > 512
                    || c.keySize % 8 != 0))) {
                throw new InvalidAlgorithmParameterException(
                        "HMAC key sizes must be within 64-512 bits, inclusive, "
                                + "and a multiple of 8");
            }
            if (c.keySize < 0) c.keySize = hmacDefaultSize(c.algorithm);
            String implied = impliedHmacDigest(c.algorithm);
            if (c.digestsSpecified) {
                if (c.digests.length != 1 || !implied.equals(c.digests[0])) {
                    throw new InvalidAlgorithmParameterException(
                            "Unsupported digests specification: "
                                    + java.util.Arrays.toString(c.digests) + ". Only "
                                    + implied + " supported for this HMAC key algorithm");
                }
            }
            c.digests = new String[] {implied};
        } else if (rsa) {
            for (String mode : c.blockModes) {
                if (!"ECB".equals(mode)) {
                    throw new InvalidAlgorithmParameterException(
                            "Unsupported block mode: " + mode + " for RSA");
                }
            }
            for (String pad : c.encPaddings) {
                if (!KeyPropertiesConstants.PADDING_NONE.equals(pad)
                        && !KeyPropertiesConstants.PADDING_PKCS1.equals(pad)
                        && !KeyPropertiesConstants.PADDING_OAEP.equals(pad)) {
                    throw new InvalidAlgorithmParameterException(
                            "Unsupported encryption padding: " + pad + " for RSA");
                }
            }
            if (c.algParamSpec != null) {
                if (!(c.algParamSpec instanceof java.security.spec.RSAKeyGenParameterSpec)) {
                    throw new InvalidAlgorithmParameterException(
                            "RSA may only use RSAKeyGenParameterSpec");
                }
                java.security.spec.RSAKeyGenParameterSpec spec =
                        (java.security.spec.RSAKeyGenParameterSpec) c.algParamSpec;
                if (c.keySize > 0 && c.keySize != spec.getKeysize()) {
                    throw new InvalidAlgorithmParameterException(
                            "RSA key size must match the algorithm parameter spec");
                }
                if (c.keySize < 0) c.keySize = spec.getKeysize();
                if (spec.getPublicExponent() == null
                        || spec.getPublicExponent().signum() <= 0) {
                    throw new InvalidAlgorithmParameterException(
                            "RSA public exponent must be positive");
                }
            }
            if (c.keySize == 0 || (c.keySize > 0 && (c.keySize < 512 || c.keySize > 8192
                    || c.keySize % 8 != 0))) {
                throw new InvalidAlgorithmParameterException(
                        "Unsupported RSA key size: " + c.keySize);
            }
            if (c.keySize < 0) c.keySize = 2048;
        } else if (ec) {
            if (c.sigPaddings.length > 0 || c.encPaddings.length > 0
                    || c.blockModes.length > 0) {
                throw new InvalidAlgorithmParameterException(
                        "Block modes and paddings are not supported for EC keys");
            }
            if (c.algParamSpec != null) {
                if (!(c.algParamSpec instanceof ECGenParameterSpec)) {
                    throw new InvalidAlgorithmParameterException(
                            "EC may only use ECGenParameterSpec");
                }
                String name = ((ECGenParameterSpec) c.algParamSpec).getName();
                int bits = ecCurveBits(name);
                if (bits == 0) {
                    throw new InvalidAlgorithmParameterException(
                            "Unsupported EC curve name: " + name);
                }
                if (c.keySize > 0 && c.keySize != bits) {
                    throw new InvalidAlgorithmParameterException(
                            "EC key size must match the EC curve");
                }
                if (c.keySize < 0) c.keySize = bits;
            } else if (c.keySize == 0 || (c.keySize > 0 && c.keySize != 224
                    && c.keySize != 256 && c.keySize != 384 && c.keySize != 521)) {
                throw new InvalidAlgorithmParameterException(
                        "Unsupported EC curve keysize: " + c.keySize);
            }
            if (c.keySize < 0) c.keySize = 256;
        }
        if ((c.purposes & KeyPropertiesConstants.PURPOSE_ENCRYPT) != 0
                && c.randomizedEncryptionRequired) {
            if (aes && containsIgnoreCase(c.blockModes, "ECB")) {
                throw new InvalidAlgorithmParameterException(
                        "Randomized encryption (IND-CPA) required but may be violated by "
                                + "block mode: ECB. See KeyGenParameterSpec documentation.");
            }
            if (rsa && containsIgnoreCase(c.encPaddings, KeyPropertiesConstants.PADDING_NONE)) {
                throw new InvalidAlgorithmParameterException(
                        "Randomized encryption (IND-CPA) required but may be violated by "
                                + "padding scheme: NoPadding. See KeyGenParameterSpec "
                                + "documentation.");
            }
        }
    }

    private static int ecCurveBits(String name) {
        if (name == null) return 0;
        if ("secp224r1".equalsIgnoreCase(name)) return 224;
        if ("secp256r1".equalsIgnoreCase(name)) return 256;
        if ("secp384r1".equalsIgnoreCase(name)) return 384;
        if ("secp521r1".equalsIgnoreCase(name)) return 521;
        return 0;
    }

    private static int keySizeOf(PublicKey key, int fallback) {
        try {
            if (key instanceof java.security.interfaces.RSAPublicKey) {
                return ((java.security.interfaces.RSAPublicKey) key).getModulus().bitLength();
            }
            if (key instanceof java.security.interfaces.ECPublicKey) {
                return ((java.security.interfaces.ECPublicKey) key).getParams()
                        .getCurve().getField().getFieldSize();
            }
        } catch (Throwable ignored) {
        }
        return fallback;
    }

    private static void store(String alias, Entry e) {
        if (alias == null || alias.isEmpty()) {
            throw new ProviderException("Raydo keystore: alias is empty");
        }
        synchronized (SoftwareKeyStore.class) {
            ensureLoaded();
            LinkedHashMap<String, Entry> candidate = new LinkedHashMap<>(ENTRIES);
            candidate.put(alias, e);
            commitEntries(candidate);
        }
    }

    private static void delete(String alias) {
        if (alias == null || alias.isEmpty()) {
            throw new ProviderException("Raydo keystore: alias is empty");
        }
        synchronized (SoftwareKeyStore.class) {
            ensureLoaded();
            if (!ENTRIES.containsKey(alias)) return;
            LinkedHashMap<String, Entry> candidate = new LinkedHashMap<>(ENTRIES);
            candidate.remove(alias);
            commitEntries(candidate);
        }
    }

    private static Entry newEntry(String type, String alg, byte[] material) {
        Entry e = new Entry();
        e.type = type;
        e.alg = alg;
        e.material = material;
        e.createdAt = System.currentTimeMillis();
        return e;
    }

    // ------------------------------------------------------------- KeyStoreSpi

    /** {@code KeyStoreSpi} over the session-private property file. */
    public static final class Store extends KeyStoreSpi {
        @Override
        public Key engineGetKey(String alias, char[] password) {
            synchronized (SoftwareKeyStore.class) {
                if (ownerMode()) {
                    Entry e = ownerLookup(alias);
                    if (e == null) return null;
                    if ("secret".equals(e.type)) return asSecret(alias, e);
                    if ("private".equals(e.type)) return asPrivate(alias, e);
                    return null;
                }
                ensureLoaded();
                Entry e = ENTRIES.get(alias);
                if (e == null) return null;
                try {
                    if ("secret".equals(e.type)) return asSecret(alias, e);
                    if ("private".equals(e.type)) return asPrivate(alias, e);
                } catch (Throwable t) {
                    throw new ProviderException("Raydo keystore: cannot decode " + alias + ": " + t);
                }
                return null;
            }
        }

        @Override
        public Certificate[] engineGetCertificateChain(String alias) {
            synchronized (SoftwareKeyStore.class) {
                if (ownerMode()) {
                    Entry e = ownerLookup(alias);
                    if (e == null || "certificate".equals(e.type)) return null;
                    return asChain(e);
                }
                ensureLoaded();
                return asChain(ENTRIES.get(alias));
            }
        }

        @Override
        public Certificate engineGetCertificate(String alias) {
            synchronized (SoftwareKeyStore.class) {
                Entry e;
                if (ownerMode()) {
                    e = ownerLookup(alias);
                } else {
                    ensureLoaded();
                    e = ENTRIES.get(alias);
                }
                if (e == null) return null;
                if ("certificate".equals(e.type) && e.material.length > 0) {
                    try {
                        CertificateFactory cf = CertificateFactory.getInstance("X.509");
                        return cf.generateCertificate(
                                new java.io.ByteArrayInputStream(e.material));
                    } catch (Throwable t) {
                        return null;
                    }
                }
                Certificate[] c = asChain(e);
                return c != null && c.length > 0 ? c[0] : null;
            }
        }

        @Override
        public Date engineGetCreationDate(String alias) {
            synchronized (SoftwareKeyStore.class) {
                Entry e;
                if (ownerMode()) {
                    e = ownerLookup(alias);
                } else {
                    ensureLoaded();
                    e = ENTRIES.get(alias);
                }
                if (e == null || e.createdAt == 0) return null;
                return new Date(e.createdAt);
            }
        }

        @Override
        public void engineSetKeyEntry(String alias, Key key, char[] password, Certificate[] chain)
                throws KeyStoreException {
            if (password != null) {
                throw new KeyStoreException(
                        "Key protection passwords are not supported by AndroidKeyStore");
            }
            if (key == null) throw new KeyStoreException("null key");
            if (key instanceof SoftwareKey) {
                throw new KeyStoreException("Cannot store a key that belongs to "
                        + "AndroidKeyStore: " + key.getClass().getName());
            }
            if (key instanceof SecretKey) {
                engineSetEntry(alias, new KeyStore.SecretKeyEntry((SecretKey) key), null);
            } else if (key instanceof PrivateKey) {
                if (chain == null || chain.length == 0) {
                    throw new KeyStoreException(
                            "Must supply at least one Certificate with PrivateKey");
                }
                engineSetEntry(alias, new KeyStore.PrivateKeyEntry((PrivateKey) key, chain),
                        null);
            } else {
                throw new KeyStoreException("unsupported key " + key.getClass().getName());
            }
        }

        @Override
        public void engineSetKeyEntry(String alias, byte[] key, Certificate[] chain)
                throws KeyStoreException {
            throw new KeyStoreException(
                    "Operation not supported because key encoding is unknown");
        }

        @Override
        public void engineSetCertificateEntry(String alias, Certificate cert)
                throws KeyStoreException {
            synchronized (SoftwareKeyStore.class) {
                Entry existing;
                if (ownerMode()) {
                    existing = ownerLookup(alias);
                } else {
                    ensureLoaded();
                    existing = ENTRIES.get(alias);
                }
                if (existing != null && !"certificate".equals(existing.type)) {
                    throw new KeyStoreException(
                            "Entry exists and is not a trusted certificate");
                }
                if (cert == null) throw new NullPointerException("cert == null");
                byte[] encoded;
                try {
                    encoded = cert.getEncoded();
                } catch (Throwable t) {
                    throw new KeyStoreException("certificate encoding failed", t);
                }
                if (ownerMode()) {
                    ownerImportCertificate(alias, encoded);
                    return;
                }
                Entry e = newEntry("certificate", "", new byte[0]);
                e.material = encoded;
                e.origin = KeyPropertiesConstants.ORIGIN_IMPORTED;
                store(alias, e);
            }
        }

        @Override
        public void engineDeleteEntry(String alias) {
            if (ownerMode()) {
                ownerDeleteAlias(alias);
                return;
            }
            delete(alias);
        }

        @Override
        public Enumeration<String> engineAliases() {
            synchronized (SoftwareKeyStore.class) {
                if (ownerMode()) {
                    return new Vector<>(
                            java.util.Arrays.asList(ownerListAliases())).elements();
                }
                ensureLoaded();
                return new Vector<>(ENTRIES.keySet()).elements();
            }
        }

        @Override
        public boolean engineContainsAlias(String alias) {
            synchronized (SoftwareKeyStore.class) {
                if (ownerMode()) return ownerContainsAlias(alias);
                ensureLoaded();
                return ENTRIES.containsKey(alias);
            }
        }

        @Override
        public int engineSize() {
            synchronized (SoftwareKeyStore.class) {
                if (ownerMode()) return ownerListAliases().length;
                ensureLoaded();
                return ENTRIES.size();
            }
        }

        @Override
        public boolean engineIsKeyEntry(String alias) {
            synchronized (SoftwareKeyStore.class) {
                Entry e;
                if (ownerMode()) {
                    e = ownerLookup(alias);
                } else {
                    ensureLoaded();
                    e = ENTRIES.get(alias);
                }
                return e != null && !"certificate".equals(e.type);
            }
        }

        @Override
        public String engineGetCertificateAlias(Certificate cert) {
            synchronized (SoftwareKeyStore.class) {
                if (cert == null) return null;
                try {
                    byte[] want = cert.getEncoded();
                    if (ownerMode()) {
                        for (String alias : ownerListAliases()) {
                            Entry e = ownerLookup(alias);
                            if (e != null && "certificate".equals(e.type)
                                    && java.util.Arrays.equals(want, e.material)) {
                                return alias;
                            }
                        }
                        return null;
                    }
                    ensureLoaded();
                    for (java.util.Map.Entry<String, Entry> me : ENTRIES.entrySet()) {
                        Entry e = me.getValue();
                        if ("certificate".equals(e.type)
                                && java.util.Arrays.equals(want, e.material)) {
                            return me.getKey();
                        }
                    }
                } catch (Throwable ignored) {
                }
                return null;
            }
        }

        @Override
        public boolean engineIsCertificateEntry(String alias) {
            synchronized (SoftwareKeyStore.class) {
                Entry e;
                if (ownerMode()) {
                    e = ownerLookup(alias);
                } else {
                    ensureLoaded();
                    e = ENTRIES.get(alias);
                }
                return e != null && "certificate".equals(e.type);
            }
        }

        @Override
        public KeyStore.Entry engineGetEntry(String alias, KeyStore.ProtectionParameter protParam) {
            synchronized (SoftwareKeyStore.class) {
                Entry e;
                if (ownerMode()) {
                    e = ownerLookup(alias);
                } else {
                    ensureLoaded();
                    e = ENTRIES.get(alias);
                }
                if (e == null) return null;
                try {
                    if ("secret".equals(e.type)) {
                        return new KeyStore.SecretKeyEntry(asSecret(alias, e));
                    }
                    if ("private".equals(e.type)) {
                        Certificate[] chain = asChain(e);
                        return new KeyStore.PrivateKeyEntry(
                                asPrivate(alias, e),
                                chain != null ? chain : new Certificate[0]);
                    }
                    if ("certificate".equals(e.type)) {
                        Certificate cert = engineGetCertificate(alias);
                        return cert != null ? new KeyStore.TrustedCertificateEntry(cert) : null;
                    }
                } catch (Throwable t) {
                    throw new ProviderException("Raydo keystore: cannot read " + alias + ": " + t);
                }
                return null;
            }
        }

        /**
         * AOSP's {@code AndroidKeyStoreSpi.engineSetEntry}: TrustedCertificateEntry
         * replaces any existing alias, while private/secret imports validate the
         * protection parameter and key material explicitly.
         */
        @Override
        public void engineSetEntry(String alias, KeyStore.Entry entry,
                KeyStore.ProtectionParameter protParam) throws KeyStoreException {
            if (entry == null) throw new KeyStoreException("entry == null");
            if (entry instanceof KeyStore.TrustedCertificateEntry) {
                KeyStore.TrustedCertificateEntry tr =
                        (KeyStore.TrustedCertificateEntry) entry;
                Certificate cert = tr.getTrustedCertificate();
                if (cert == null) throw new KeyStoreException("cert == null");
                byte[] encoded;
                try {
                    encoded = cert.getEncoded();
                } catch (Throwable t) {
                    throw new KeyStoreException("certificate encoding failed", t);
                }
                if (ownerMode()) {
                    ownerImportCertificate(alias, encoded);
                    return;
                }
                Entry e = newEntry("certificate", "", new byte[0]);
                e.material = encoded;
                e.origin = KeyPropertiesConstants.ORIGIN_IMPORTED;
                store(alias, e);
                return;
            }
            if (protParam != null && !(protParam instanceof KeyProtection)
                    && !(protParam instanceof KeyStoreParameter)) {
                throw new KeyStoreException("Unsupported protection parameter class:"
                        + protParam.getClass().getName() + ". Supported: "
                        + KeyProtection.class.getName() + ", "
                        + KeyStoreParameter.class.getName());
            }
            if (entry instanceof KeyStore.SecretKeyEntry) {
                importSecret(alias, ((KeyStore.SecretKeyEntry) entry).getSecretKey(), protParam);
            } else if (entry instanceof KeyStore.PrivateKeyEntry) {
                KeyStore.PrivateKeyEntry p = (KeyStore.PrivateKeyEntry) entry;
                importPrivate(alias, p.getPrivateKey(), p.getCertificateChain(), protParam);
            } else {
                throw new KeyStoreException(
                        "Unsupported entry type: " + entry.getClass().getName());
            }
        }

        private static SpecConstraints legacyConstraints(String algorithm)
                throws KeyStoreException {
            SpecConstraints c = new SpecConstraints();
            c.algorithm = algorithm;
            c.purposes = allowedPurposes(algorithm);
            c.randomizedEncryptionRequired = true;
            if ("AES".equals(algorithm)) {
                c.blockModes = new String[] {KeyPropertiesConstants.BLOCK_MODE_GCM,
                        KeyPropertiesConstants.BLOCK_MODE_CBC};
                c.encPaddings = new String[] {KeyPropertiesConstants.PADDING_NONE,
                        KeyPropertiesConstants.PADDING_PKCS7};
            } else if (isHmac(algorithm)) {
                c.digestsSpecified = false;
            } else if ("RSA".equals(algorithm)) {
                c.purposes = KeyPropertiesConstants.PURPOSE_ENCRYPT
                        | KeyPropertiesConstants.PURPOSE_DECRYPT
                        | KeyPropertiesConstants.PURPOSE_SIGN
                        | KeyPropertiesConstants.PURPOSE_VERIFY;
                c.randomizedEncryptionRequired = false;
                c.sigPaddings = new String[] {"PKCS1", "PSS"};
                c.encPaddings = new String[] {KeyPropertiesConstants.PADDING_NONE,
                        KeyPropertiesConstants.PADDING_PKCS1,
                        KeyPropertiesConstants.PADDING_OAEP};
                c.digestsSpecified = true;
                c.digests = new String[] {"NONE", "MD5", "SHA-1", "SHA-224", "SHA-256",
                        "SHA-384", "SHA-512"};
            } else if ("EC".equals(algorithm)) {
                c.purposes = KeyPropertiesConstants.PURPOSE_SIGN
                        | KeyPropertiesConstants.PURPOSE_VERIFY;
                c.digestsSpecified = true;
                c.digests = new String[] {"NONE", "SHA-1", "SHA-224", "SHA-256", "SHA-384",
                        "SHA-512"};
            }
            try {
                validateConstraints(c);
            } catch (InvalidAlgorithmParameterException e) {
                throw new KeyStoreException(e.getMessage(), e);
            }
            return c;
        }

        private static SpecConstraints importConstraints(String algorithm,
                KeyStore.ProtectionParameter protParam) throws KeyStoreException {
            if (protParam instanceof KeyProtection) {
                SpecConstraints c;
                try {
                    c = fromProtection((KeyProtection) protParam, algorithm);
                    validateConstraints(c);
                } catch (InvalidAlgorithmParameterException e) {
                    throw new KeyStoreException(e.getMessage(), e);
                }
                return c;
            }
            if (protParam == null || protParam instanceof KeyStoreParameter) {
                return legacyConstraints(algorithm);
            }
            throw new KeyStoreException("Unsupported protection parameter class:"
                    + protParam.getClass().getName());
        }

        private static void copyConstraints(Entry e, SpecConstraints c) {
            e.purposes = c.purposes;
            e.validStart = c.validStart;
            e.validEndOrigination = c.validEndOrigination;
            e.validEndConsumption = c.validEndConsumption;
            e.blockModes = c.blockModes.clone();
            e.encPaddings = c.encPaddings.clone();
            e.sigPaddings = c.sigPaddings.clone();
            e.digests = c.digests.clone();
            e.randomizedEncryptionRequired = c.randomizedEncryptionRequired;
        }

        private static void importSecret(String alias, SecretKey key,
                KeyStore.ProtectionParameter protParam) throws KeyStoreException {
            if (key == null) throw new KeyStoreException("secret key == null");
            if (key instanceof SoftwareKey) {
                throw new KeyStoreException("Cannot store a key that belongs to "
                        + "AndroidKeyStore: " + key.getClass().getName());
            }
            String algorithm = key.getAlgorithm();
            if (algorithm == null || (!"AES".equals(algorithm) && !isHmac(algorithm))) {
                throw new KeyStoreException(
                        "Unsupported secret key algorithm: " + algorithm);
            }
            String format = key.getFormat();
            if (format == null) {
                throw new KeyStoreException(
                        "Only secret keys that export their key material are supported");
            }
            if (!"RAW".equals(format)) {
                throw new KeyStoreException(
                        "Unsupported secret key material export format: " + format);
            }
            byte[] material = key.getEncoded();
            if (material == null || material.length == 0) {
                throw new KeyStoreException(
                        "Key did not export its key material despite supporting RAW format export");
            }
            int bits = material.length * 8;
            if ("AES".equals(algorithm) && bits != 128 && bits != 192 && bits != 256) {
                throw new KeyStoreException("Unsupported AES key size: " + bits);
            }
            if (isHmac(algorithm)
                    && (bits < 64 || bits > 512 || bits % 8 != 0)) {
                throw new KeyStoreException("Unsupported HMAC key size: " + bits);
            }
            SpecConstraints c = importConstraints(algorithm, protParam);
            if (ownerMode()) {
                ownerImportSecret(alias, algorithm, material.clone(), c);
                return;
            }
            Entry e = newEntry("secret", algorithm, material.clone());
            e.keySize = bits;
            e.origin = KeyPropertiesConstants.ORIGIN_IMPORTED;
            copyConstraints(e, c);
            store(alias, e);
        }

        private static void importPrivate(String alias, PrivateKey key, Certificate[] chain,
                KeyStore.ProtectionParameter protParam) throws KeyStoreException {
            if (key == null) throw new KeyStoreException("private key == null");
            if (key instanceof SoftwareKey) {
                throw new KeyStoreException("Cannot store a key that belongs to "
                        + "AndroidKeyStore: " + key.getClass().getName());
            }
            String format = key.getFormat();
            if (!"PKCS#8".equals(format)) {
                throw new KeyStoreException("Unsupported private key export format: "
                        + format + ". Only private keys which export their key material in "
                        + "PKCS#8 format are supported.");
            }
            byte[] encoded = key.getEncoded();
            if (encoded == null || encoded.length == 0) {
                throw new KeyStoreException("Private key did not export any key material");
            }
            String algorithm = key.getAlgorithm();
            if (algorithm == null || (!"RSA".equals(algorithm) && !"EC".equals(algorithm))) {
                throw new KeyStoreException(
                        "Unsupported private key algorithm: " + algorithm);
            }
            if (chain == null || chain.length == 0) {
                throw new KeyStoreException(
                        "Must supply at least one Certificate with PrivateKey");
            }
            byte[][] chainBytes = new byte[chain.length][];
            for (int i = 0; i < chain.length; i++) {
                if (!(chain[i] instanceof java.security.cert.X509Certificate)) {
                    throw new KeyStoreException(
                            "Certificate chain contains a non-X.509 certificate");
                }
                try {
                    chainBytes[i] = chain[i].getEncoded();
                } catch (Throwable t) {
                    throw new KeyStoreException("Failed to encode certificate #" + i, t);
                }
            }
            SpecConstraints c = importConstraints(algorithm, protParam);
            int keySize = keySizeOf(chain[0].getPublicKey(), 0);
            byte[] publicMaterial = chain[0].getPublicKey().getEncoded();
            if (ownerMode()) {
                ownerImportPrivate(alias, algorithm, encoded.clone(), publicMaterial,
                        chainBytes, keySize, c);
                return;
            }
            Entry e = newEntry("private", algorithm, encoded.clone());
            e.publicMaterial = publicMaterial;
            e.chain = chainBytes;
            e.keySize = keySize;
            e.origin = KeyPropertiesConstants.ORIGIN_IMPORTED;
            copyConstraints(e, c);
            store(alias, e);
        }

        @Override
        public boolean engineEntryInstanceOf(String alias, Class<? extends KeyStore.Entry> entryClass) {
            if (entryClass == null) return false;
            if (entryClass.isAssignableFrom(KeyStore.SecretKeyEntry.class)) {
                return "secret".equals(typeOf(alias));
            }
            if (entryClass.isAssignableFrom(KeyStore.PrivateKeyEntry.class)) {
                return "private".equals(typeOf(alias));
            }
            if (entryClass.isAssignableFrom(KeyStore.TrustedCertificateEntry.class)) {
                return "certificate".equals(typeOf(alias));
            }
            return false;
        }

        private static String typeOf(String alias) {
            synchronized (SoftwareKeyStore.class) {
                Entry e;
                if (ownerMode()) {
                    e = ownerLookup(alias);
                } else {
                    ensureLoaded();
                    e = ENTRIES.get(alias);
                }
                return e == null ? null : e.type;
            }
        }

        @Override
        public void engineLoad(InputStream stream, char[] password) {
            if (stream != null) {
                throw new IllegalArgumentException("InputStream not supported");
            }
            if (password != null) {
                throw new IllegalArgumentException("password not supported");
            }
            if (ownerMode()) return;
            synchronized (SoftwareKeyStore.class) {
                ensureLoaded();
            }
        }

        @Override
        public void engineLoad(KeyStore.LoadStoreParameter param) {
            if (param != null) {
                throw new IllegalArgumentException(
                        "Unsupported param type: " + param.getClass());
            }
            if (ownerMode()) return;
            synchronized (SoftwareKeyStore.class) {
                ensureLoaded();
            }
        }

        @Override
        public void engineStore(OutputStream stream, char[] password) {
            throw new UnsupportedOperationException(
                    "Can not serialize AndroidKeyStore to OutputStream");
        }

        @Override
        public void engineStore(KeyStore.LoadStoreParameter param) {
            throw new UnsupportedOperationException(
                    "Can not serialize AndroidKeyStore to OutputStream");
        }
    }

    // ------------------------------------------------------------- generators

    private abstract static class Gen extends KeyGeneratorSpi {
        private KeyGenParameterSpec spec;
        private SpecConstraints constraints;
        private SecureRandom random = new SecureRandom();

        /** The JCA algorithm name this generator produces. */
        abstract String jcaAlgorithm();

        private void reset() {
            spec = null;
            constraints = null;
        }

        @Override
        protected void engineInit(SecureRandom r) {
            throw new UnsupportedOperationException("Cannot initialize without a "
                    + KeyGenParameterSpec.class.getName() + " parameter");
        }

        @Override
        protected void engineInit(int keysize, SecureRandom r) throws InvalidParameterException {
            throw new UnsupportedOperationException("Cannot initialize without a "
                    + KeyGenParameterSpec.class.getName() + " parameter");
        }

        @Override
        protected void engineInit(AlgorithmParameterSpec params, SecureRandom r)
                throws InvalidAlgorithmParameterException {
            reset();
            if (!(params instanceof KeyGenParameterSpec)) {
                throw new InvalidAlgorithmParameterException("Cannot initialize without a "
                        + KeyGenParameterSpec.class.getName() + " parameter");
            }
            KeyGenParameterSpec s = (KeyGenParameterSpec) params;
            if (s.getKeystoreAlias() == null) {
                throw new InvalidAlgorithmParameterException(
                        "KeyStore entry alias not provided");
            }
            SpecConstraints c;
            try {
                c = fromSpec(s, jcaAlgorithm());
                validateConstraints(c);
            } catch (InvalidAlgorithmParameterException e) {
                reset();
                throw e;
            } catch (RuntimeException e) {
                reset();
                throw new InvalidAlgorithmParameterException(e);
            }
            spec = s;
            constraints = c;
            if (r != null) random = r;
        }

        @Override
        protected SecretKey engineGenerateKey() {
            KeyGenParameterSpec s = spec;
            SpecConstraints c = constraints;
            if (s == null || c == null) {
                throw new IllegalStateException("Not initialized");
            }
            String algorithm = jcaAlgorithm();
            String alias = s.getKeystoreAlias();
            if (ownerMode()) {
                Entry e = ownerGenerate(alias, algorithm, c, OP_GENERATE_SYMMETRIC);
                return new StoreSecretKey(alias, algorithm, e);
            }
            int bits = c.keySize;
            byte[] material = new byte[(bits + 7) / 8];
            random.nextBytes(material);
            Entry e = newEntry("secret", algorithm, material);
            e.keySize = bits;
            e.origin = KeyPropertiesConstants.ORIGIN_GENERATED;
            Store.copyConstraints(e, c);
            store(alias, e);
            return new StoreSecretKey(alias, algorithm, e);
        }
    }

    /** {@code KeyGenerator} for {@code AES}; the alias becomes a store entry. */
    public static final class AesKeyGen extends Gen {
        @Override
        String jcaAlgorithm() {
            return "AES";
        }
    }

    /** {@code KeyGenerator} for {@code HmacSHA256}. */
    public static final class HmacSHA256KeyGen extends Gen {
        @Override
        String jcaAlgorithm() {
            return "HmacSHA256";
        }
    }

    /** {@code KeyGenerator} for {@code HmacSHA384}. */
    public static final class HmacSHA384KeyGen extends Gen {
        @Override
        String jcaAlgorithm() {
            return "HmacSHA384";
        }
    }

    /** {@code KeyGenerator} for {@code HmacSHA512}. */
    public static final class HmacSHA512KeyGen extends Gen {
        @Override
        String jcaAlgorithm() {
            return "HmacSHA512";
        }
    }

    /** {@code KeyGenerator} for {@code HmacSHA1}. */
    public static final class HmacSHA1KeyGen extends Gen {
        @Override
        String jcaAlgorithm() {
            return "HmacSHA1";
        }
    }

    /**
     * {@code KeyPairGenerator} for RSA/EC. The pair is produced by the
     * platform's default (software) JCA provider, the private half is kept
     * under the alias and a self-signed certificate is generated for it — the
     * shape {@code AndroidKeyStoreSpi} gives a generated key pair
     * ({@code getCertificateChain(alias).length == 1}).
     */
    public abstract static class KeyPairGen extends KeyPairGeneratorSpi {
        /** The JCA key algorithm (`RSA`/`EC`); each service has its own class. */
        abstract String keyAlgorithm();

        private KeyGenParameterSpec spec;
        private SpecConstraints constraints;
        private SecureRandom random = new SecureRandom();

        private void reset() {
            spec = null;
            constraints = null;
        }

        @Override
        public void initialize(int keysize, SecureRandom r) {
            throw new IllegalArgumentException(KeyGenParameterSpec.class.getName()
                    + " required to initialize this KeyPairGenerator");
        }

        @Override
        public void initialize(AlgorithmParameterSpec params, SecureRandom r)
                throws InvalidAlgorithmParameterException {
            reset();
            if (!(params instanceof KeyGenParameterSpec)) {
                throw new InvalidAlgorithmParameterException("Must supply params of type "
                        + KeyGenParameterSpec.class.getName());
            }
            KeyGenParameterSpec s = (KeyGenParameterSpec) params;
            if (s.getKeystoreAlias() == null) {
                throw new InvalidAlgorithmParameterException(
                        "KeyStore entry alias not provided");
            }
            SpecConstraints c;
            try {
                c = fromSpec(s, keyAlgorithm());
                validateConstraints(c);
            } catch (InvalidAlgorithmParameterException e) {
                reset();
                throw e;
            } catch (RuntimeException e) {
                reset();
                throw new InvalidAlgorithmParameterException(e);
            }
            spec = s;
            constraints = c;
            if (r != null) random = r;
        }

        @Override
        public KeyPair generateKeyPair() {
            KeyGenParameterSpec s = spec;
            SpecConstraints c = constraints;
            if (s == null || c == null) {
                throw new IllegalStateException("Not initialized");
            }
            String algorithm = keyAlgorithm();
            int bits = c.keySize;
            String alias = s.getKeystoreAlias();
            if (ownerMode()) {
                try {
                    Entry e = ownerGenerate(alias, algorithm, c, OP_GENERATE_ASYMMETRIC);
                    PublicKey pub = asPublic(e);
                    if (pub == null || e.publicMaterial.length == 0) {
                        throw new ProviderException("Raydo keystore: owner returned no public key");
                    }
                    return new KeyPair(new StorePublicKey(e.publicMaterial, pub),
                            new StorePrivateKey(alias, algorithm, e));
                } catch (ProviderException ex) {
                    throw ex;
                } catch (Throwable t) {
                    throw new ProviderException("key pair generation failed: " + t, t);
                }
            }
            try {
                KeyPairGenerator kpg = null;
                for (Provider p : Security.getProviders()) {
                    if (p instanceof SoftwareKeyStore || p instanceof GuardProvider) continue;
                    try {
                        KeyPairGenerator candidate = KeyPairGenerator.getInstance(algorithm, p);
                        if ("EC".equals(algorithm)
                                && c.algParamSpec instanceof ECGenParameterSpec) {
                            candidate.initialize((ECGenParameterSpec) c.algParamSpec, random);
                        } else if ("RSA".equals(algorithm)
                                && c.algParamSpec instanceof
                                java.security.spec.RSAKeyGenParameterSpec) {
                            candidate.initialize(c.algParamSpec, random);
                        } else {
                            candidate.initialize(bits, random);
                        }
                        kpg = candidate;
                        break;
                    } catch (Throwable ignored) {
                        // try the next platform provider
                    }
                }
                if (kpg == null) {
                    throw new ProviderException("No platform " + algorithm
                            + " KeyPairGenerator available");
                }
                KeyPair kp = kpg.generateKeyPair();
                Entry e = newEntry("private", algorithm, kp.getPrivate().getEncoded());
                e.publicMaterial = kp.getPublic().getEncoded();
                e.keySize = keySizeOf(kp.getPublic(), bits);
                e.origin = KeyPropertiesConstants.ORIGIN_GENERATED;
                Store.copyConstraints(e, c);
                e.chain = new byte[][] {selfSigned(alias, kp)};
                store(alias, e);
                return new KeyPair(new StorePublicKey(e.publicMaterial, kp.getPublic()),
                        new StorePrivateKey(alias, algorithm, e));
            } catch (ProviderException ex) {
                throw ex;
            } catch (Throwable t) {
                Throwable cause = t instanceof java.lang.reflect.InvocationTargetException
                        ? t.getCause() : t;
                throw new ProviderException("key pair generation failed: " + cause, cause);
            }
        }
    }

    /**
     * The public half a generated key pair reports. It is the platform's own
     * public key; the wrapper exists so callers see one key type per alias
     * (AOSP returns an {@code AndroidKeyStorePublicKey} here).
     */
    static final class StorePublicKey implements PublicKey {
        private final byte[] encoded;
        private final PublicKey delegate;

        StorePublicKey(byte[] encoded, PublicKey delegate) {
            this.encoded = encoded == null ? new byte[0] : encoded.clone();
            this.delegate = delegate;
        }

        @Override
        public String getAlgorithm() {
            return delegate.getAlgorithm();
        }

        @Override
        public String getFormat() {
            return delegate.getFormat();
        }

        @Override
        public byte[] getEncoded() {
            return encoded.clone();
        }
    }

    /** {@code KeyPairGenerator} for RSA. */
    public static final class RsaKeyPairGen extends KeyPairGen {
        @Override
        String keyAlgorithm() {
            return "RSA";
        }
    }

    /** {@code KeyPairGenerator} for EC (P-256 by default). */
    public static final class EcKeyPairGen extends KeyPairGen {
        @Override
        String keyAlgorithm() {
            return "EC";
        }
    }

    // ------------------------------------------------------------- KeyInfo SPIs

    /**
     * Build the framework's {@link android.security.keystore.KeyInfo} for an
     * entry. The 22-argument constructor is {@code @hide}; its exact descriptor
     * was read from this image's {@code framework/classes3.dex} and is invoked
     * reflectively, which is how {@code AndroidKeyStoreSecretKeyFactorySpi}
     * builds it inside the framework.
     */
    private static KeySpec keyInfo(String alias, Entry e) {
        try {
            Class<?> c = Class.forName("android.security.keystore.KeyInfo");
            java.lang.reflect.Constructor<?> ctor = c.getDeclaredConstructor(
                    String.class, boolean.class, int.class, int.class,
                    Date.class, Date.class, Date.class, int.class,
                    String[].class, String[].class, String[].class, String[].class,
                    boolean.class, int.class, int.class,
                    boolean.class, boolean.class, boolean.class, boolean.class, boolean.class,
                    int.class, int.class);
            ctor.setAccessible(true);
            return (KeySpec) ctor.newInstance(
                    alias,
                    /* insideSecureHardware */ false,
                    e.origin,
                    e.keySize,
                    e.validStart > 0 ? new Date(e.validStart) : null,
                    e.validEndOrigination > 0 ? new Date(e.validEndOrigination) : null,
                    e.validEndConsumption > 0 ? new Date(e.validEndConsumption) : null,
                    e.purposes,
                    e.encPaddings,
                    e.sigPaddings,
                    e.digests,
                    e.blockModes,
                    /* userAuthenticationRequired */ false,
                    /* userAuthenticationValidityDurationSeconds */ -1,
                    /* userAuthenticationType */ 0,
                    /* enforcedBySecureHardware */ false,
                    /* userAuthenticationValidWhileOnBody */ false,
                    /* trustedUserPresenceRequired */ false,
                    /* invalidatedByBiometricEnrollment */ false,
                    /* userConfirmationRequired */ false,
                    KeyPropertiesConstants.SECURITY_LEVEL_SOFTWARE,
                    /* remainingUsageCount */ -1);
        } catch (Throwable t) {
            Throwable cause = t instanceof java.lang.reflect.InvocationTargetException
                    ? t.getCause() : t;
            throw new ProviderException("Raydo keystore: cannot build KeyInfo: " + cause, cause);
        }
    }

    private static KeySpec keyInfoFor(Key key) throws java.security.spec.InvalidKeySpecException {
        Entry e = entryOf(key);
        if (e == null) {
            throw new java.security.spec.InvalidKeySpecException(
                    "Key is not a key of this AndroidKeyStore");
        }
        return keyInfo(((SoftwareKey) key).alias, e);
    }

    abstract static class InfoFactory extends SecretKeyFactorySpi {
        @Override
        public SecretKey engineGenerateSecret(KeySpec keySpec)
                throws java.security.spec.InvalidKeySpecException {
            throw new java.security.spec.InvalidKeySpecException(
                    "To generate secret key in Android Keystore, use KeyGenerator initialized with "
                            + KeyGenParameterSpec.class.getName());
        }

        @Override
        protected SecretKey engineTranslateKey(SecretKey key)
                throws java.security.InvalidKeyException {
            if (key == null) {
                throw new java.security.InvalidKeyException("key == null");
            }
            if (!(key instanceof StoreSecretKey)) {
                throw new java.security.InvalidKeyException(
                        "To import a secret key into Android Keystore, use KeyStore.setEntry");
            }
            return key;
        }
    }

    /** {@code SecretKeyFactory} whose only job is {@code KeyInfo}. */
    public static class SecretKeyInfoFactory extends InfoFactory {
        @Override
        protected KeySpec engineGetKeySpec(SecretKey key, Class<?> keySpec)
                throws java.security.spec.InvalidKeySpecException {
            if (keySpec == null) {
                throw new java.security.spec.InvalidKeySpecException("keySpecClass == null");
            }
            if (!(key instanceof StoreSecretKey)) {
                throw new java.security.spec.InvalidKeySpecException(
                        "Only Android KeyStore secret keys supported: "
                                + (key == null ? "null" : key.getClass().getName()));
            }
            if (SecretKeySpec.class.isAssignableFrom(keySpec)) {
                throw new java.security.spec.InvalidKeySpecException(
                        "Key material export of Android KeyStore keys is not supported");
            }
            if (!"android.security.keystore.KeyInfo".equals(keySpec.getName())) {
                throw new java.security.spec.InvalidKeySpecException(
                        "Unsupported key spec: " + keySpec.getName());
            }
            return keyInfoFor(key);
        }
    }

    /** {@code SecretKeyFactory} for {@code HmacSHA256}. */
    public static final class HmacSHA256InfoFactory extends SecretKeyInfoFactory {
    }

    /** {@code SecretKeyFactory} for {@code HmacSHA384}. */
    public static final class HmacSHA384InfoFactory extends SecretKeyInfoFactory {
    }

    /** {@code SecretKeyFactory} for {@code HmacSHA512}. */
    public static final class HmacSHA512InfoFactory extends SecretKeyInfoFactory {
    }

    /** {@code SecretKeyFactory} for {@code HmacSHA1}. */
    public static final class HmacSHA1InfoFactory extends SecretKeyInfoFactory {
    }

    /** {@code KeyFactory} whose only job is {@code KeyInfo}. */
    public abstract static class KeyInfoFactory extends KeyFactorySpi {
        @Override
        protected PublicKey engineGeneratePublic(KeySpec keySpec)
                throws java.security.spec.InvalidKeySpecException {
            throw new java.security.spec.InvalidKeySpecException(
                    "To generate a key pair in Android Keystore, use KeyPairGenerator initialized "
                            + "with " + KeyGenParameterSpec.class.getName());
        }

        @Override
        protected PrivateKey engineGeneratePrivate(KeySpec keySpec)
                throws java.security.spec.InvalidKeySpecException {
            throw new java.security.spec.InvalidKeySpecException(
                    "To generate a key pair in Android Keystore, use KeyPairGenerator initialized "
                            + "with " + KeyGenParameterSpec.class.getName());
        }

        @Override
        protected Key engineTranslateKey(Key key) throws java.security.InvalidKeyException {
            if (key == null) {
                throw new java.security.InvalidKeyException("key == null");
            }
            if (!(key instanceof StorePrivateKey) && !(key instanceof StorePublicKey)) {
                throw new java.security.InvalidKeyException(
                        "To import a key into Android Keystore, use KeyStore.setEntry");
            }
            return key;
        }

        @Override
        protected <T extends KeySpec> T engineGetKeySpec(Key key, Class<T> keySpec)
                throws java.security.spec.InvalidKeySpecException {
            if (key == null) {
                throw new java.security.spec.InvalidKeySpecException("key == null");
            }
            if (!(key instanceof StorePrivateKey) && !(key instanceof StorePublicKey)) {
                throw new java.security.spec.InvalidKeySpecException(
                        "Unsupported key type: " + key.getClass().getName()
                                + ". This KeyFactory supports only Android Keystore asymmetric "
                                + "keys");
            }
            if (keySpec == null) {
                throw new java.security.spec.InvalidKeySpecException("keySpecClass == null");
            }
            if ("android.security.keystore.KeyInfo".equals(keySpec.getName())) {
                if (!(key instanceof StorePrivateKey)) {
                    throw new java.security.spec.InvalidKeySpecException(
                            "Unsupported key type: " + key.getClass().getName()
                                    + ". KeyInfo can be obtained only for Android Keystore "
                                    + "private keys");
                }
                return keySpec.cast(keyInfoFor(key));
            }
            if (X509EncodedKeySpec.class.equals(keySpec)) {
                if (!(key instanceof StorePublicKey)) {
                    throw new java.security.spec.InvalidKeySpecException(
                            "Unsupported key type: " + key.getClass().getName()
                                    + ". X509EncodedKeySpec can be obtained only for Android "
                                    + "Keystore public keys");
                }
                return keySpec.cast(new X509EncodedKeySpec(key.getEncoded()));
            }
            if (PKCS8EncodedKeySpec.class.equals(keySpec)) {
                if (key instanceof StorePrivateKey) {
                    throw new java.security.spec.InvalidKeySpecException(
                            "Key material export of Android Keystore private keys is not "
                                    + "supported");
                }
                throw new java.security.spec.InvalidKeySpecException(
                        "Cannot export key material of public key in PKCS#8 format. Only X.509 "
                                + "format (X509EncodedKeySpec) supported for public keys.");
            }
            if (java.security.spec.RSAPublicKeySpec.class.equals(keySpec)) {
                if (key instanceof StorePublicKey) {
                    PublicKey delegate = ((StorePublicKey) key).delegate;
                    if (delegate instanceof java.security.interfaces.RSAPublicKey) {
                        java.security.interfaces.RSAPublicKey rsa =
                                (java.security.interfaces.RSAPublicKey) delegate;
                        return keySpec.cast(new java.security.spec.RSAPublicKeySpec(
                                rsa.getModulus(), rsa.getPublicExponent()));
                    }
                }
                throw new java.security.spec.InvalidKeySpecException(
                        "Obtaining RSAPublicKeySpec not supported for " + key.getAlgorithm()
                                + " " + (key instanceof StorePrivateKey ? "private" : "public")
                                + " key");
            }
            if (java.security.spec.ECPublicKeySpec.class.equals(keySpec)) {
                if (key instanceof StorePublicKey) {
                    PublicKey delegate = ((StorePublicKey) key).delegate;
                    if (delegate instanceof java.security.interfaces.ECPublicKey) {
                        java.security.interfaces.ECPublicKey ec =
                                (java.security.interfaces.ECPublicKey) delegate;
                        return keySpec.cast(new java.security.spec.ECPublicKeySpec(
                                ec.getW(), ec.getParams()));
                    }
                }
                throw new java.security.spec.InvalidKeySpecException(
                        "Obtaining ECPublicKeySpec not supported for " + key.getAlgorithm() + " "
                                + (key instanceof StorePrivateKey ? "private" : "public")
                                + " key");
            }
            throw new java.security.spec.InvalidKeySpecException(
                    "Unsupported key spec: " + keySpec.getName());
        }
    }

    /** {@code KeyFactory} for {@code RSA}. */
    public static final class RsaKeyInfoFactory extends KeyInfoFactory {
    }

    /** {@code KeyFactory} for {@code EC}. */
    public static final class EcKeyInfoFactory extends KeyInfoFactory {
    }

    // ---------------------------------------------------------- guard provider

    /**
     * The per-operation checks AOSP's keystore performs. Installed at provider
     * position 1 so it sees every {@code Cipher}/{@code Mac} initialisation
     * before a functional provider does — the position and purpose of AOSP's
     * {@code AndroidKeyStoreBCWorkaroundProvider}. Keys that did not come from
     * this store are delegated untouched, so a turn of the shim on cannot
     * change how a non-keystore key behaves.
     */
    public static final class GuardProvider extends Provider {
        private static final long serialVersionUID = 1L;
        public static final String PROVIDER_NAME = "AndroidKeyStoreBCWorkaround";

        private static final String[][] CIPHERS = {
            {"AES/CBC/PKCS5Padding", "AES/CBC/PKCS7Padding", "AES/CBC/NoPadding",
                "AES/ECB/PKCS5Padding", "AES/ECB/PKCS7Padding", "AES/ECB/NoPadding",
                "AES/CTR/NoPadding", "AES/GCM/NoPadding"},
            {"RSA/ECB/PKCS1Padding", "RSA/ECB/NoPadding", "RSA/None/PKCS1Padding",
                "RSA/ECB/OAEPPadding", "RSA/None/OAEPPadding",
                "RSA/ECB/OAEPWithSHA-256AndMGF1Padding",
                "RSA/ECB/OAEPWithSHA-1AndMGF1Padding",
                "RSA/ECB/OAEPWithSHA-224AndMGF1Padding",
                "RSA/ECB/OAEPWithSHA-384AndMGF1Padding",
                "RSA/ECB/OAEPWithSHA-512AndMGF1Padding",
                "RSA/None/OAEPWithSHA-256AndMGF1Padding",
                "RSA/None/OAEPWithSHA-1AndMGF1Padding",
                "RSA/None/OAEPWithSHA-224AndMGF1Padding",
                "RSA/None/OAEPWithSHA-384AndMGF1Padding",
                "RSA/None/OAEPWithSHA-512AndMGF1Padding"},
        };

        GuardProvider() {
            super(PROVIDER_NAME, 1.0, "Raydo AndroidKeyStore use-time checks");
            for (String[] group : CIPHERS) {
                for (String t : group) {
                    putService(new GuardService(this, "Cipher", t,
                            GuardCipher.class.getName(), null, null));
                }
            }
            putService(new GuardService(this, "Mac", "HmacSHA256",
                    GuardHmacSHA256.class.getName(), null, null));
            putService(new GuardService(this, "Mac", "HmacSHA384",
                    GuardHmacSHA384.class.getName(), null, null));
            putService(new GuardService(this, "Mac", "HmacSHA512",
                    GuardHmacSHA512.class.getName(), null, null));
            putService(new GuardService(this, "Mac", "HmacSHA1",
                    GuardHmacSHA1.class.getName(), null, null));
            // Signature is guarded too: our private keys are opaque (AOSP
            // behaviour), so the platform provider needs the material rebuilt
            // from the store's entry to be able to sign.
            for (String s : SIGNATURES) {
                putService(new GuardService(this, "Signature", s,
                        GuardSignature.class.getName(), null, null));
            }
        }

        private static final String[] SIGNATURES = {
            "SHA256withRSA", "SHA1withRSA", "SHA224withRSA", "SHA384withRSA",
            "SHA512withRSA", "SHA1withRSA/PSS", "SHA224withRSA/PSS",
            "SHA256withRSA/PSS", "SHA384withRSA/PSS", "SHA512withRSA/PSS",
            "SHA256withECDSA", "SHA1withECDSA", "SHA224withECDSA",
            "SHA384withECDSA", "SHA512withECDSA",
            "NONEwithRSA", "NONEwithECDSA",
        };
    }

    /**
     * The transformation the SPI was instantiated for. JCA's `CipherSpi`
     * contract does not pass it to the SPI, so the service that created the
     * instance records it for the constructor on the same thread.
     */
    private static final ThreadLocal<String> PENDING_TRANSFORMATION = new ThreadLocal<>();

    /** {@code Provider.Service} that names the transformation to its SPI. */
    static final class GuardService extends Provider.Service {
        GuardService(Provider provider, String type, String algorithm,
                String className, java.util.List<String> aliases,
                java.util.Map<String, String> attributes) {
            super(provider, type, algorithm, className, aliases, attributes);
        }

        /**
         * AOSP's `AndroidKeyStore*Provider` registers its services with
         * `SupportedKeyClasses`, so the platform provider is only offered keys
         * that came from the keystore. Reproduced here: a plain
         * `SecretKeySpec`/Conscrypt key is never routed through the guard (the
         * JCA skips a service whose `supportsParameter` says no), which keeps
         * `Cipher.getProvider()` honest for both paths.
         */
        @Override
        public boolean supportsParameter(Object parameter) {
            if (!(parameter instanceof Key)) return false;
            return parameter instanceof SoftwareKey || parameter instanceof StorePublicKey;
        }

        @Override
        public Object newInstance(Object parameter) throws java.security.NoSuchAlgorithmException {
            PENDING_TRANSFORMATION.set(getAlgorithm());
            try {
                return super.newInstance(parameter);
            } finally {
                PENDING_TRANSFORMATION.remove();
            }
        }
    }

    // ------------------------------------------------ refusals (AOSP shapes)

    /*
     * Refusals use AOSP's own exception types and messages, so an app that
     * catches `InvalidKeyException`/`KeyExpiredException`/
     * `KeyNotYetValidException`/`UserNotAuthenticatedException` behaves as it
     * would on a device. The mapping is `android.security.keystore2.
     * KeyStoreCryptoOperationUtils` (API 34; class read out of this image's
     * `framework/classes3.dex` with `dexdump`):
     *
     *   KM_ERROR_KEY_EXPIRED            -> KeyExpiredException()
     *   KM_ERROR_KEY_NOT_YET_VALID      -> KeyNotYetValidException()
     *   KM_ERROR_CALLER_NONCE_PROHIBITED-> InvalidAlgorithmParameterException(
     *                                       "Caller-provided IV not permitted")
     *   KM_ERROR_INVALID_NONCE          -> InvalidAlgorithmParameterException(
     *                                       "Invalid IV")
     *   otherwise                       -> InvalidKeyException(
     *                                       "Keystore operation failed",
     *                                       KeyStoreException(code, detail))
     *
     * The refusal is *not* swallowed by `javax.crypto.Cipher`'s delayed
     * provider selection any more: the key objects are opaque (above), so a
     * second provider cannot init with them, and `Cipher.tryCombinations`
     * rethrows the FIRST provider's exception (this image's `core-oj`
     * bytecode: the first failure is remembered and rethrown). Measured in
     * `results/compat/K5.md` (K5c).
     */
    private static final int KM_ERROR_INCOMPATIBLE_BLOCK_MODE = -8;
    private static final int KM_ERROR_INCOMPATIBLE_PURPOSE = -3;
    private static final int KM_ERROR_INCOMPATIBLE_ALGORITHM = -5;
    private static final int KM_ERROR_INCOMPATIBLE_PADDING_MODE = -11;
    private static final int KM_ERROR_INCOMPATIBLE_DIGEST = -13;

    /**
     * Refuse an operation on a key whose characteristics do not allow it.
     * Returns the live entry for keys of this store, or null for foreign keys.
     */
    private static Entry checkUse(Key key, int requiredPurpose) throws InvalidKeyException {
        if (!(key instanceof SoftwareKey)) return null;
        Entry e = entryOf(key);
        if (e == null) {
            throw new android.security.keystore.KeyPermanentlyInvalidatedException();
        }
        String alias = ((SoftwareKey) key).alias;
        long now = System.currentTimeMillis();
        if (e.validStart > 0 && now < e.validStart) {
            throw new android.security.keystore.KeyNotYetValidException();
        }
        long end = (requiredPurpose == KeyPropertiesConstants.PURPOSE_DECRYPT
                || requiredPurpose == KeyPropertiesConstants.PURPOSE_VERIFY
                || requiredPurpose == KeyPropertiesConstants.PURPOSE_AGREE_KEY)
                ? e.validEndConsumption : e.validEndOrigination;
        if (end > 0 && now > end) {
            throw new android.security.keystore.KeyExpiredException();
        }
        if ((e.purposes & requiredPurpose) == 0) {
            throw invalidKeyException(KM_ERROR_INCOMPATIBLE_PURPOSE, "key \"" + alias
                    + "\" does not have " + purposeName(requiredPurpose)
                    + " (purposes=0x" + Integer.toHexString(e.purposes) + ")");
        }
        return e;
    }

    /**
     * AOSP's generic operation refusal: `InvalidKeyException("Keystore
     * operation failed", KeyStoreException(keymasterCode, detail))`.
     */
    private static InvalidKeyException invalidKeyException(int keymasterCode, String detail) {
        return new InvalidKeyException("Keystore operation failed",
                keyStoreException(keymasterCode, detail));
    }

    /**
     * `android.security.KeyStoreException(int, String)` is hidden from the
     * public `android.jar` (its `(int, String)` constructor is flagged BLOCKED),
     * so it is constructed reflectively; the guest has no hidden-API
     * enforcement (verified in `Experiments: K5b`). If the constructor is ever
     * unavailable the cause still identifies the refusal — never silently no
     * exception thrown.
     */
    private static Exception keyStoreException(int code, String detail) {
        try {
            Class<?> cls = Class.forName("android.security.KeyStoreException");
            return (Exception) cls.getConstructor(int.class, String.class)
                    .newInstance(code, detail);
        } catch (Throwable t) {
            return new IllegalStateException("keymaster code " + code + ": " + detail, t);
        }
    }

    private static String purposeName(int purpose) {
        switch (purpose) {
            case KeyPropertiesConstants.PURPOSE_ENCRYPT:
                return "PURPOSE_ENCRYPT";
            case KeyPropertiesConstants.PURPOSE_DECRYPT:
                return "PURPOSE_DECRYPT";
            case KeyPropertiesConstants.PURPOSE_SIGN:
                return "PURPOSE_SIGN";
            case KeyPropertiesConstants.PURPOSE_VERIFY:
                return "PURPOSE_VERIFY";
            case KeyPropertiesConstants.PURPOSE_WRAP_KEY:
                return "PURPOSE_WRAP_KEY";
            case KeyPropertiesConstants.PURPOSE_AGREE_KEY:
                return "PURPOSE_AGREE_KEY";
            default:
                return "purpose 0x" + Integer.toHexString(purpose);
        }
    }

    /** Delegate a transformation to the first provider after this one. */
    private static Cipher delegate(String transformation) throws java.security.NoSuchAlgorithmException {
        for (Provider p : Security.getProviders()) {
            if (p instanceof GuardProvider) continue;
            try {
                return Cipher.getInstance(transformation, p);
            } catch (Throwable ignored) {
                // try the next provider
            }
        }
        throw new java.security.NoSuchAlgorithmException(transformation);
    }

    private static Mac delegateMac(String algorithm) throws java.security.NoSuchAlgorithmException {
        for (Provider p : Security.getProviders()) {
            if (p instanceof GuardProvider) continue;
            try {
                return Mac.getInstance(algorithm, p);
            } catch (Throwable ignored) {
                // try the next provider
            }
        }
        throw new java.security.NoSuchAlgorithmException(algorithm);
    }

    /** {@code Cipher} SPI: enforce this store's key characteristics, then delegate. */
    public static final class GuardCipher extends CipherSpi {
        private Cipher target;
        private final String transformation;
        private String transformAlg;
        private String transformMode;
        private String transformPadding;
        private boolean ownerModeActive;
        private long ownerOpId;
        private byte[] ownerIv;
        private int ownerTagLen;
        private String ownerKeyAlg;

        /** JCA instantiates an SPI through its public no-arg constructor. */
        public GuardCipher() {
            this.transformation = PENDING_TRANSFORMATION.get();
            parseTransformation();
        }

        private void parseTransformation() {
            if (transformation == null) return;
            String[] parts = transformation.split("/", -1);
            if (parts.length < 1 || parts.length > 3) {
                throw new ProviderException("Unsupported transformation: " + transformation);
            }
            transformAlg = parts[0];
            transformMode = parts.length > 1 ? parts[1] : null;
            transformPadding = parts.length > 2 ? parts[2] : null;
        }

        private String currentTransformation() {
            if (transformAlg == null) return transformation;
            StringBuilder sb = new StringBuilder();
            sb.append(transformAlg);
            if (transformMode != null) sb.append('/').append(transformMode);
            if (transformPadding != null) sb.append('/').append(transformPadding);
            return sb.toString();
        }

        private static String canonicalCipherPadding(String padding) {
            if (padding == null) return null;
            if ("NoPadding".equalsIgnoreCase(padding)) {
                return KeyPropertiesConstants.PADDING_NONE;
            }
            if ("PKCS5Padding".equalsIgnoreCase(padding)
                    || "PKCS7Padding".equalsIgnoreCase(padding)) {
                return KeyPropertiesConstants.PADDING_PKCS7;
            }
            if ("PKCS1Padding".equalsIgnoreCase(padding)) {
                return KeyPropertiesConstants.PADDING_PKCS1;
            }
            if ("OAEPPadding".equalsIgnoreCase(padding)
                    || (padding.length() >= 8
                    && padding.regionMatches(true, 0, "OAEPWith", 0, 8))) {
                return KeyPropertiesConstants.PADDING_OAEP;
            }
            return padding;
        }

        private static String oaepDigest(String padding) {
            if (padding == null) return "SHA-1";
            String p = padding.toUpperCase(java.util.Locale.US);
            if (p.contains("SHA-256") || p.contains("SHA256")) return "SHA-256";
            if (p.contains("SHA-224") || p.contains("SHA224")) return "SHA-224";
            if (p.contains("SHA-384") || p.contains("SHA384")) return "SHA-384";
            if (p.contains("SHA-512") || p.contains("SHA512")) return "SHA-512";
            if (p.contains("SHA-1") || p.contains("SHA1")) return "SHA-1";
            return "SHA-1";
        }

        private void prepare(int opmode, Key key, AlgorithmParameterSpec params,
                AlgorithmParameters rawParams, SecureRandom random) throws InvalidKeyException,
                InvalidAlgorithmParameterException {
            String t = currentTransformation();
            if (t == null || transformAlg == null) {
                throw new InvalidKeyException("AndroidKeyStoreGuard: unknown transformation");
            }
            boolean encrypting;
            int purpose;
            if (opmode == Cipher.ENCRYPT_MODE || opmode == Cipher.WRAP_MODE) {
                encrypting = true;
                purpose = KeyPropertiesConstants.PURPOSE_ENCRYPT;
            } else if (opmode == Cipher.DECRYPT_MODE || opmode == Cipher.UNWRAP_MODE) {
                encrypting = false;
                purpose = KeyPropertiesConstants.PURPOSE_DECRYPT;
            } else {
                throw new InvalidKeyException("Unsupported opmode: " + opmode);
            }
            Entry e = null;
            if (key instanceof SoftwareKey) {
                e = entryOf(key);
                if (e == null) {
                    throw new android.security.keystore.KeyPermanentlyInvalidatedException();
                }
                if (e.ownerBacked) {
                    prepareOwner(opmode, key, e, encrypting, params, rawParams);
                    return;
                }
            }
            e = checkUse(key, purpose);
            if (e != null) {
                String expectAlg = "secret".equals(e.type) ? "AES" : e.alg;
                if (!transformAlg.equalsIgnoreCase(expectAlg)) {
                    throw invalidKeyException(KM_ERROR_INCOMPATIBLE_ALGORITHM, "key \""
                            + ((SoftwareKey) key).alias + "\" algorithm " + expectAlg
                            + " cannot perform " + transformAlg + " cipher operation");
                }
                String aa = transformAlg.toUpperCase(java.util.Locale.US);
                if ("AES".equals(aa)) {
                    if (transformMode == null || e.blockModes.length == 0
                            || !containsIgnoreCase(e.blockModes, transformMode)) {
                        throw invalidKeyException(KM_ERROR_INCOMPATIBLE_BLOCK_MODE,
                                "block mode " + transformMode + " is not permitted for key \""
                                        + ((SoftwareKey) key).alias + "\"");
                    }
                    String pad = canonicalCipherPadding(transformPadding);
                    if (pad == null || e.encPaddings.length == 0
                            || !containsIgnoreCase(e.encPaddings, pad)) {
                        throw invalidKeyException(KM_ERROR_INCOMPATIBLE_PADDING_MODE,
                                "padding " + transformPadding + " is not permitted for key \""
                                        + ((SoftwareKey) key).alias + "\"");
                    }
                } else if ("RSA".equals(aa)) {
                    if (e.blockModes.length > 0 && transformMode != null
                            && !"None".equalsIgnoreCase(transformMode)
                            && !containsIgnoreCase(e.blockModes, transformMode)) {
                        throw invalidKeyException(KM_ERROR_INCOMPATIBLE_BLOCK_MODE,
                                "block mode " + transformMode + " is not permitted for key \""
                                        + ((SoftwareKey) key).alias + "\"");
                    }
                    String pad = canonicalCipherPadding(transformPadding);
                    if (pad == null || e.encPaddings.length == 0
                            || !containsIgnoreCase(e.encPaddings, pad)) {
                        throw invalidKeyException(KM_ERROR_INCOMPATIBLE_PADDING_MODE,
                                "padding " + transformPadding + " is not permitted for key \""
                                        + ((SoftwareKey) key).alias + "\"");
                    }
                    if (KeyPropertiesConstants.PADDING_OAEP.equals(pad)) {
                        String digest = oaepDigest(transformPadding);
                        if (e.digests.length == 0
                                || !containsIgnoreCase(e.digests, digest)) {
                            throw invalidKeyException(KM_ERROR_INCOMPATIBLE_DIGEST,
                                    "digest " + digest + " is not permitted for key \""
                                            + ((SoftwareKey) key).alias + "\"");
                        }
                    }
                }
                if (encrypting && e.randomizedEncryptionRequired
                        && "AES".equals(aa)
                        && (params != null || rawParams != null)) {
                    // AOSP: KM_ERROR_CALLER_NONCE_PROHIBITED -> this exact message.
                    throw new InvalidAlgorithmParameterException(
                            "Caller-provided IV not permitted");
                }
            }
            Key material;
            if (e == null) {
                if (key instanceof StorePublicKey) {
                    PublicKey untinted = ((StorePublicKey) key).delegate;
                    if (!transformAlg.equalsIgnoreCase(untinted.getAlgorithm())) {
                        throw invalidKeyException(KM_ERROR_INCOMPATIBLE_ALGORITHM,
                                "public key algorithm " + untinted.getAlgorithm()
                                        + " cannot perform " + transformAlg
                                        + " cipher operation");
                    }
                    material = untinted;
                } else {
                    material = key;
                }
            } else {
                material = "secret".equals(e.type) ? materialSecret(key) : materialPrivate(key);
                if (material == null) {
                    throw new InvalidKeyException("Keystore operation failed");
                }
            }
            try {
                target = delegate(t);
                if (params != null) {
                    target.init(opmode, material, params, random);
                } else if (rawParams != null) {
                    target.init(opmode, material, rawParams, random);
                } else {
                    target.init(opmode, material, random);
                }
            } catch (InvalidKeyException | InvalidAlgorithmParameterException ex) {
                throw ex;
            } catch (Throwable ex) {
                throw new InvalidKeyException("AndroidKeyStoreGuard: " + t + ": " + ex, ex);
            }
        }

        /** Route an owner-backed key operation through the Session owner. */
        private void prepareOwner(int opmode, Key key, Entry e, boolean encrypting,
                AlgorithmParameterSpec params, AlgorithmParameters rawParams)
                throws InvalidKeyException, InvalidAlgorithmParameterException {
            if (ownerOpId != 0) {
                try {
                    ownerAbort(ownerOpId);
                } catch (Throwable ignored) {
                }
                ownerOpId = 0;
            }
            AlgorithmParameterSpec spec = params;
            if (spec == null && rawParams != null) {
                spec = specOf(rawParams);
            }
            byte[] iv = new byte[0];
            int tagLen = 0;
            String oaepDigest = null;
            String oaepMgfDigest = null;
            byte[] oaepLabel = new byte[0];
            if (spec instanceof GCMParameterSpec) {
                GCMParameterSpec gcm = (GCMParameterSpec) spec;
                if (gcm.getIV() != null) iv = gcm.getIV();
                tagLen = gcm.getTLen();
            } else if (spec instanceof IvParameterSpec) {
                byte[] supplied = ((IvParameterSpec) spec).getIV();
                if (supplied != null) iv = supplied;
            } else if (spec instanceof OAEPParameterSpec) {
                OAEPParameterSpec oaep = (OAEPParameterSpec) spec;
                if (!"MGF1".equalsIgnoreCase(oaep.getMGFAlgorithm())) {
                    throw new InvalidAlgorithmParameterException(
                            "unsupported OAEP MGF algorithm "
                                    + oaep.getMGFAlgorithm());
                }
                oaepDigest = normalizeOaepDigestForWire(oaep.getDigestAlgorithm());
                AlgorithmParameterSpec mgf = oaep.getMGFParameters();
                if (!(mgf instanceof java.security.spec.MGF1ParameterSpec)) {
                    throw new InvalidAlgorithmParameterException(
                            "unsupported OAEP MGF parameters");
                }
                oaepMgfDigest = normalizeOaepDigestForWire(
                        ((java.security.spec.MGF1ParameterSpec) mgf).getDigestAlgorithm());
                PSource source = oaep.getPSource();
                if (source != null && !(source instanceof PSource.PSpecified)) {
                    throw new InvalidAlgorithmParameterException(
                            "unsupported OAEP parameter source");
                }
                if (source != null) {
                    byte[] label = ((PSource.PSpecified) source).getValue();
                    if (label != null && label.length > 0) {
                        throw new InvalidAlgorithmParameterException(
                                "unsupported non-empty OAEP label");
                    }
                }
            }
            int opKind = encrypting ? OP_KIND_CIPHER_ENCRYPT : OP_KIND_CIPHER_DECRYPT;
            OwnerOpResult result;
            try {
                result = ownerBegin(e.handleId, e.generation, opKind,
                        currentTransformation(), iv, tagLen,
                        oaepDigest, oaepMgfDigest, oaepLabel);
            } catch (IllegalStateException ex) {
                throw new android.security.keystore.KeyPermanentlyInvalidatedException();
            }
            if (result.status != KS_OK) {
                throwOwnerBeginRefusal(result);
            }
            if (result.opId == 0) {
                throw new InvalidKeyException("Keystore operation failed");
            }
            ownerModeActive = true;
            ownerOpId = result.opId;
            ownerIv = result.data.length > 0 ? result.data.clone()
                    : (iv.length > 0 ? iv.clone() : null);
            ownerTagLen = tagLen;
            ownerKeyAlg = transformAlg == null ? "" : transformAlg.toUpperCase(java.util.Locale.US);
            target = null;
        }

        private void ownerAad(byte[] input, int offset, int len) {
            if (offset < 0 || len < 0 || input == null
                    || offset > input.length - len) {
                throw new ArrayIndexOutOfBoundsException();
            }
            OwnerOpResult result;
            try {
                result = ownerUpdateAad(ownerOpId, input, offset, len);
            } catch (IllegalStateException ex) {
                throw new IllegalStateException("Keystore operation failed", ex);
            }
            if (result.status != KS_OK) {
                throw new IllegalStateException(result.detail == null || result.detail.isEmpty()
                        ? "Keystore operation failed" : result.detail);
            }
        }

        @Override
        protected void engineSetMode(String mode) {
            transformMode = mode;
        }

        @Override
        protected void engineSetPadding(String padding) {
            transformPadding = padding;
        }

        @Override
        protected void engineInit(int opmode, Key key, SecureRandom random)
                throws InvalidKeyException {
            try {
                prepare(opmode, key, null, null, random);
            } catch (InvalidAlgorithmParameterException e) {
                throw new InvalidKeyException(e.getMessage(), e);
            }
        }

        @Override
        protected void engineInit(int opmode, Key key, AlgorithmParameterSpec params,
                SecureRandom random) throws InvalidKeyException, InvalidAlgorithmParameterException {
            prepare(opmode, key, params, null, random);
        }

        @Override
        protected void engineInit(int opmode, Key key, AlgorithmParameters params,
                SecureRandom random) throws InvalidKeyException, InvalidAlgorithmParameterException {
            AlgorithmParameterSpec spec = params == null ? null : specOf(params);
            prepare(opmode, key, spec, spec == null ? params : null, random);
        }

        private static AlgorithmParameterSpec specOf(AlgorithmParameters params) {
            try {
                return params.getParameterSpec(javax.crypto.spec.GCMParameterSpec.class);
            } catch (Throwable ignored) {
            }
            try {
                return params.getParameterSpec(IvParameterSpec.class);
            } catch (Throwable ignored) {
            }
            try {
                return params.getParameterSpec(OAEPParameterSpec.class);
            } catch (Throwable t) {
                return null;
            }
        }

        private AlgorithmParameters ownerParameters() {
            if (ownerIv == null || ownerIv.length == 0) return null;
            String mode = transformMode == null ? ""
                    : transformMode.toUpperCase(java.util.Locale.US);
            try {
                if ("GCM".equals(mode)) {
                    AlgorithmParameters ap = AlgorithmParameters.getInstance("GCM");
                    ap.init(new GCMParameterSpec(
                            ownerTagLen > 0 ? ownerTagLen : 128, ownerIv));
                    return ap;
                }
                if ("CBC".equals(mode) || "CTR".equals(mode)) {
                    AlgorithmParameters ap = AlgorithmParameters.getInstance("AES");
                    ap.init(new IvParameterSpec(ownerIv));
                    return ap;
                }
            } catch (Throwable ignored) {
                // No parameters available for this transformation.
            }
            return null;
        }

        @Override
        protected void engineUpdateAAD(byte[] input, int offset, int len) {
            if (ownerModeActive) {
                if (ownerOpId == 0) throw new IllegalStateException("Cipher not initialized");
                ownerAad(input, offset, len);
                return;
            }
            target.updateAAD(input, offset, len);
        }

        @Override
        protected void engineUpdateAAD(java.nio.ByteBuffer src) {
            if (ownerModeActive) {
                if (ownerOpId == 0) throw new IllegalStateException("Cipher not initialized");
                if (src == null) throw new IllegalArgumentException("src == null");
                byte[] bytes = new byte[src.remaining()];
                src.get(bytes);
                ownerAad(bytes, 0, bytes.length);
                return;
            }
            target.updateAAD(src);
        }

        @Override
        protected byte[] engineUpdate(byte[] input, int offset, int len) {
            if (ownerModeActive) {
                if (ownerOpId == 0) throw new IllegalStateException("Cipher not initialized");
                if (offset < 0 || len < 0 || input == null
                        || offset > input.length - len) {
                    throw new ArrayIndexOutOfBoundsException();
                }
                if (len > 0) {
                    OwnerOpResult result;
                    try {
                        result = ownerUpdate(ownerOpId, input, offset, len);
                    } catch (IllegalStateException ex) {
                        throw new IllegalStateException("Keystore operation failed", ex);
                    }
                    if (result.status != KS_OK) {
                        throw new IllegalStateException(result.detail == null
                                || result.detail.isEmpty()
                                ? "Keystore operation failed" : result.detail);
                    }
                }
                return new byte[0];
            }
            return target.update(input, offset, len);
        }

        @Override
        protected int engineUpdate(byte[] input, int offset, int len, byte[] output, int outOff)
                throws javax.crypto.ShortBufferException {
            if (ownerModeActive) {
                engineUpdate(input, offset, len);
                return 0;
            }
            return target.update(input, offset, len, output, outOff);
        }

        @Override
        protected byte[] engineDoFinal(byte[] input, int offset, int len)
                throws javax.crypto.IllegalBlockSizeException, javax.crypto.BadPaddingException {
            if (ownerModeActive) {
                if (ownerOpId == 0) throw new IllegalStateException("Cipher not initialized");
                long op = ownerOpId;
                ownerOpId = 0;
                OwnerOpResult result;
                try {
                    result = ownerFinish(op, input, offset, len);
                } catch (IllegalStateException ex) {
                    throw new IllegalStateException("Keystore operation failed", ex);
                }
                if (result.status != KS_OK) {
                    try {
                        throwOwnerFinishStatus(result);
                    } catch (javax.crypto.IllegalBlockSizeException
                            | javax.crypto.BadPaddingException ex) {
                        throw ex;
                    } catch (java.security.SignatureException ex) {
                        throw new IllegalStateException(ex.getMessage(), ex);
                    }
                }
                return result.data;
            }
            return target.doFinal(input, offset, len);
        }

        @Override
        protected int engineDoFinal(byte[] input, int offset, int len, byte[] output, int outOff)
                throws javax.crypto.ShortBufferException, javax.crypto.IllegalBlockSizeException,
                javax.crypto.BadPaddingException {
            if (ownerModeActive) {
                byte[] out = engineDoFinal(input, offset, len);
                if (out.length > output.length - outOff) {
                    throw new javax.crypto.ShortBufferException();
                }
                System.arraycopy(out, 0, output, outOff, out.length);
                return out.length;
            }
            return target.doFinal(input, offset, len, output, outOff);
        }

        @Override
        protected byte[] engineWrap(Key key)
                throws javax.crypto.IllegalBlockSizeException, InvalidKeyException {
            if (ownerModeActive) {
                byte[] encoded = key.getEncoded();
                if (encoded == null) {
                    throw new InvalidKeyException("Cannot wrap key without an encoding");
                }
                try {
                    return engineDoFinal(encoded, 0, encoded.length);
                } catch (javax.crypto.BadPaddingException ex) {
                    throw new javax.crypto.IllegalBlockSizeException(ex.toString());
                }
            }
            if (target == null) throw new IllegalStateException("Not initialized");
            return target.wrap(key);
        }

        @Override
        protected Key engineUnwrap(byte[] wrappedKey, String wrappedKeyAlgorithm,
                int wrappedKeyType) throws InvalidKeyException,
                java.security.NoSuchAlgorithmException {
            if (ownerModeActive) {
                byte[] plain;
                try {
                    plain = engineDoFinal(wrappedKey, 0, wrappedKey.length);
                } catch (javax.crypto.IllegalBlockSizeException
                        | javax.crypto.BadPaddingException ex) {
                    throw new InvalidKeyException("Cannot unwrap key", ex);
                }
                if (wrappedKeyType == Cipher.SECRET_KEY) {
                    return new SecretKeySpec(plain, wrappedKeyAlgorithm);
                }
                if (wrappedKeyType == Cipher.PRIVATE_KEY) {
                    try {
                        return KeyFactory.getInstance(wrappedKeyAlgorithm)
                                .generatePrivate(new PKCS8EncodedKeySpec(plain));
                    } catch (java.security.spec.InvalidKeySpecException ex) {
                        throw new InvalidKeyException("Cannot unwrap private key", ex);
                    }
                }
                if (wrappedKeyType == Cipher.PUBLIC_KEY) {
                    try {
                        return KeyFactory.getInstance(wrappedKeyAlgorithm)
                                .generatePublic(new X509EncodedKeySpec(plain));
                    } catch (java.security.spec.InvalidKeySpecException ex) {
                        throw new InvalidKeyException("Cannot unwrap public key", ex);
                    }
                }
                throw new InvalidKeyException("Unsupported wrapped key type: " + wrappedKeyType);
            }
            if (target == null) throw new IllegalStateException("Not initialized");
            return target.unwrap(wrappedKey, wrappedKeyAlgorithm, wrappedKeyType);
        }

        @Override
        protected int engineGetBlockSize() {
            if (ownerModeActive) {
                return "AES".equals(ownerKeyAlg) ? 16 : 0;
            }
            return target == null ? 16 : target.getBlockSize();
        }

        @Override
        protected byte[] engineGetIV() {
            if (ownerModeActive) {
                return ownerIv == null ? null : ownerIv.clone();
            }
            return target == null ? null : target.getIV();
        }

        @Override
        protected int engineGetOutputSize(int inputLen) {
            if (ownerModeActive) {
                return "AES".equals(ownerKeyAlg) ? inputLen + 32 : inputLen + 256;
            }
            return target == null ? inputLen + 16 : target.getOutputSize(inputLen);
        }

        @Override
        protected AlgorithmParameters engineGetParameters() {
            if (ownerModeActive) {
                return ownerParameters();
            }
            return target == null ? null : target.getParameters();
        }
    }

    /**
     * {@code Signature} SPI: enforce SIGN purpose/validity/algorithm/digest/
     * padding, then delegate with the material rebuilt from the store (the
     * caller's private key is opaque). Verify with a public key is delegated
     * without key-characteristic restrictions, as on AOSP.
     */
    public static final class GuardSignature extends java.security.SignatureSpi {
        private final String transformation;
        private String digest;
        private String keyAlg;
        private String sigPadding;
        private Signature target;
        private boolean ownerSigning;
        private long ownerOpId;
        private long ownerHandleId;
        private int ownerGeneration;

        /** JCA instantiates an SPI through its public no-arg constructor. */
        public GuardSignature() {
            this.transformation = PENDING_TRANSFORMATION.get();
            parseTransformation();
        }

        private void parseTransformation() {
            if (transformation == null) return;
            int with = transformation.toUpperCase(java.util.Locale.US).indexOf("WITH");
            if (with <= 0) return;
            String d = transformation.substring(0, with).toUpperCase(java.util.Locale.US);
            if (d.equals("SHA1") || d.equals("SHA-1")) digest = "SHA-1";
            else if (d.equals("SHA224") || d.equals("SHA-224")) digest = "SHA-224";
            else if (d.equals("SHA256") || d.equals("SHA-256")) digest = "SHA-256";
            else if (d.equals("SHA384") || d.equals("SHA-384")) digest = "SHA-384";
            else if (d.equals("SHA512") || d.equals("SHA-512")) digest = "SHA-512";
            else if (d.equals("MD5")) digest = "MD5";
            else if (d.equals("NONE")) digest = "NONE";
            else digest = d;
            String rest = transformation.substring(with + 4);
            int slash = rest.indexOf('/');
            String alg = slash >= 0 ? rest.substring(0, slash) : rest;
            String pad = slash >= 0 ? rest.substring(slash + 1) : null;
            if (alg.equalsIgnoreCase("RSA")) {
                keyAlg = "RSA";
                sigPadding = pad == null ? "PKCS1"
                        : ("PSS".equalsIgnoreCase(pad) ? "PSS" : pad);
            } else if (alg.equalsIgnoreCase("ECDSA")) {
                keyAlg = "EC";
                sigPadding = null;
            } else {
                keyAlg = alg;
            }
        }

        private Signature target() throws java.security.NoSuchAlgorithmException {
            if (target == null) {
                String alg = transformation;
                if (alg == null) {
                    throw new java.security.NoSuchAlgorithmException("AndroidKeyStoreGuard");
                }
                for (Provider p : Security.getProviders()) {
                    if (p instanceof GuardProvider) continue;
                    try {
                        target = Signature.getInstance(alg, p);
                        return target;
                    } catch (Throwable ignoredEx) {
                        // next provider
                    }
                }
                throw new java.security.NoSuchAlgorithmException(alg);
            }
            return target;
        }

        private void checkSign(PrivateKey privateKey) throws InvalidKeyException {
            if (!(privateKey instanceof SoftwareKey)) return;
            Entry e = checkUse(privateKey, KeyPropertiesConstants.PURPOSE_SIGN);
            if (e == null || !"private".equals(e.type)) {
                throw invalidKeyException(KM_ERROR_INCOMPATIBLE_ALGORITHM,
                        "key does not support signing");
            }
            String alias = ((SoftwareKey) privateKey).alias;
            if (keyAlg == null || !keyAlg.equalsIgnoreCase(e.alg)) {
                throw invalidKeyException(KM_ERROR_INCOMPATIBLE_ALGORITHM,
                        "key \"" + alias + "\" algorithm " + e.alg
                                + " cannot sign with " + keyAlg);
            }
            if (digest == null || e.digests.length == 0
                    || !containsIgnoreCase(e.digests, digest)) {
                throw invalidKeyException(KM_ERROR_INCOMPATIBLE_DIGEST,
                        "digest " + digest + " is not permitted for key \"" + alias + "\"");
            }
            if ("RSA".equalsIgnoreCase(keyAlg)) {
                if (sigPadding == null || e.sigPaddings.length == 0
                        || !containsIgnoreCase(e.sigPaddings, sigPadding)) {
                    throw invalidKeyException(KM_ERROR_INCOMPATIBLE_PADDING_MODE,
                            "signature padding " + sigPadding + " is not permitted for key \""
                                    + alias + "\"");
                }
            }
        }

        private void beginOwnerSign(Entry e) throws InvalidKeyException {
            OwnerOpResult result;
            try {
                result = ownerBegin(e.handleId, e.generation, OP_KIND_SIGN,
                        transformation, new byte[0], 0);
            } catch (IllegalStateException ex) {
                throw new android.security.keystore.KeyPermanentlyInvalidatedException();
            }
            if (result.status != KS_OK) {
                try {
                    throwOwnerBeginRefusal(result);
                } catch (InvalidAlgorithmParameterException ex) {
                    throw new InvalidKeyException(ex.getMessage(), ex);
                }
            }
            if (result.opId == 0) {
                throw new InvalidKeyException("Keystore operation failed");
            }
            ownerOpId = result.opId;
        }

        private void ensureOwnerSignOp() throws java.security.SignatureException {
            if (ownerOpId != 0) return;
            OwnerOpResult result;
            try {
                result = ownerBegin(ownerHandleId, ownerGeneration, OP_KIND_SIGN,
                        transformation, new byte[0], 0);
            } catch (IllegalStateException ex) {
                ownerSigning = false;
                throw new java.security.SignatureException(
                        "Keystore key is no longer valid", ex);
            }
            if (result.status != KS_OK) {
                ownerSigning = false;
                throw new java.security.SignatureException(
                        result.detail == null || result.detail.isEmpty()
                                ? "Keystore operation failed" : result.detail);
            }
            if (result.opId == 0) {
                throw new java.security.SignatureException("Keystore operation failed");
            }
            ownerOpId = result.opId;
        }

        private void abortOwnerOp() {
            if (ownerOpId != 0) {
                try {
                    ownerAbort(ownerOpId);
                } catch (Throwable ignored) {
                }
                ownerOpId = 0;
            }
        }

        @Override
        protected void engineInitVerify(PublicKey publicKey) throws InvalidKeyException {
            abortOwnerOp();
            ownerSigning = false;
            PublicKey material = publicKey instanceof StorePublicKey
                    ? ((StorePublicKey) publicKey).delegate : publicKey;
            try {
                target().initVerify(material);
            } catch (java.security.NoSuchAlgorithmException e) {
                throw new InvalidKeyException("Keystore operation failed", e);
            }
        }

        @Override
        protected void engineInitSign(PrivateKey privateKey) throws InvalidKeyException {
            engineInitSign(privateKey, null);
        }

        @Override
        protected void engineInitSign(PrivateKey privateKey, SecureRandom random)
                throws InvalidKeyException {
            if (privateKey instanceof SoftwareKey) {
                Entry e = entryOf(privateKey);
                if (e == null) {
                    throw new android.security.keystore.KeyPermanentlyInvalidatedException();
                }
                if (e.ownerBacked) {
                    abortOwnerOp();
                    ownerSigning = true;
                    ownerHandleId = e.handleId;
                    ownerGeneration = e.generation;
                    ownerOpId = 0;
                    target = null;
                    beginOwnerSign(e);
                    return;
                }
            }
            abortOwnerOp();
            ownerSigning = false;
            checkSign(privateKey);
            PrivateKey material = privateKey instanceof SoftwareKey
                    ? materialPrivate(privateKey) : privateKey;
            if (material == null) {
                throw new InvalidKeyException("Keystore operation failed");
            }
            try {
                if (random == null) {
                    target().initSign(material);
                } else {
                    target().initSign(material, random);
                }
            } catch (java.security.NoSuchAlgorithmException e) {
                throw new InvalidKeyException("Keystore operation failed", e);
            }
        }

        @Override
        protected void engineUpdate(byte b) throws java.security.SignatureException {
            if (ownerSigning) {
                ensureOwnerSignOp();
                OwnerOpResult result;
                try {
                    result = ownerUpdate(ownerOpId, new byte[] {b}, 0, 1);
                } catch (IllegalStateException ex) {
                    throw new java.security.SignatureException("Keystore operation failed", ex);
                }
                if (result.status != KS_OK) {
                    throw new java.security.SignatureException(
                            result.detail == null || result.detail.isEmpty()
                                    ? "Keystore operation failed" : result.detail);
                }
                return;
            }
            try {
                target().update(b);
            } catch (java.security.NoSuchAlgorithmException e) {
                throw new java.security.SignatureException(e.toString());
            }
        }

        @Override
        protected void engineUpdate(byte[] b, int off, int len)
                throws java.security.SignatureException {
            if (ownerSigning) {
                if (len == 0) return;
                ensureOwnerSignOp();
                OwnerOpResult result;
                try {
                    result = ownerUpdate(ownerOpId, b, off, len);
                } catch (IllegalStateException ex) {
                    throw new java.security.SignatureException("Keystore operation failed", ex);
                }
                if (result.status != KS_OK) {
                    throw new java.security.SignatureException(
                            result.detail == null || result.detail.isEmpty()
                                    ? "Keystore operation failed" : result.detail);
                }
                return;
            }
            try {
                target().update(b, off, len);
            } catch (java.security.NoSuchAlgorithmException e) {
                throw new java.security.SignatureException(e.toString());
            }
        }

        @Override
        protected byte[] engineSign() throws java.security.SignatureException {
            if (ownerSigning) {
                ensureOwnerSignOp();
                long op = ownerOpId;
                ownerOpId = 0;
                OwnerOpResult result;
                try {
                    result = ownerFinish(op, null, 0, 0);
                } catch (IllegalStateException ex) {
                    ownerSigning = false;
                    throw new java.security.SignatureException("Keystore operation failed", ex);
                }
                if (result.status != KS_OK) {
                    try {
                        throwOwnerFinishStatus(result);
                    } catch (java.security.SignatureException ex) {
                        throw ex;
                    } catch (Exception ex) {
                        throw new java.security.SignatureException(ex.getMessage(), ex);
                    }
                }
                return result.data;
            }
            try {
                return target().sign();
            } catch (java.security.NoSuchAlgorithmException e) {
                throw new java.security.SignatureException(e.toString());
            }
        }

        @Override
        protected boolean engineVerify(byte[] sigBytes) throws java.security.SignatureException {
            try {
                return target().verify(sigBytes);
            } catch (java.security.NoSuchAlgorithmException e) {
                throw new java.security.SignatureException(e.toString());
            }
        }

        @Override
        protected void engineSetParameter(String param, Object value)
                throws java.security.InvalidParameterException {
            throw new java.security.InvalidParameterException(param);
        }

        @Override
        protected Object engineGetParameter(String param)
                throws java.security.InvalidParameterException {
            throw new java.security.InvalidParameterException(param);
        }
    }

    /** {@code Mac} SPI: same purpose/validity checks for HMAC signing keys. */
    public abstract static class GuardMac extends MacSpi {
        private final String algorithm;
        private final Mac target;
        private boolean ownerActive;
        private long ownerOpId;
        private long ownerHandleId;
        private int ownerGeneration;

        GuardMac(String algorithm) {
            this.algorithm = algorithm;
            try {
                this.target = delegateMac(algorithm);
            } catch (java.security.NoSuchAlgorithmException e) {
                throw new ProviderException("AndroidKeyStoreGuard: " + algorithm, e);
            }
        }

        private void abortOwnerOp() {
            if (ownerOpId != 0) {
                try {
                    ownerAbort(ownerOpId);
                } catch (Throwable ignored) {
                }
                ownerOpId = 0;
            }
        }

        private void ensureOwnerOp() {
            if (ownerOpId != 0) return;
            OwnerOpResult result;
            try {
                result = ownerBegin(ownerHandleId, ownerGeneration, OP_KIND_MAC,
                        algorithm, new byte[0], 0);
            } catch (IllegalStateException ex) {
                ownerActive = false;
                throw new IllegalStateException("Keystore key is no longer valid", ex);
            }
            if (result.status != KS_OK) {
                ownerActive = false;
                throw new IllegalStateException(
                        result.detail == null || result.detail.isEmpty()
                                ? "Keystore operation failed" : result.detail);
            }
            if (result.opId == 0) {
                throw new IllegalStateException("Keystore operation failed");
            }
            ownerOpId = result.opId;
        }

        @Override
        protected int engineGetMacLength() {
            return target.getMacLength();
        }

        @Override
        protected void engineInit(Key key, AlgorithmParameterSpec params)
                throws InvalidKeyException, InvalidAlgorithmParameterException {
            if (key == null) {
                throw new InvalidKeyException("key == null");
            }
            if (!(key instanceof StoreSecretKey)) {
                throw new InvalidKeyException(
                        "Only Android KeyStore secret keys supported. Key: " + key);
            }
            if (params != null) {
                throw new InvalidAlgorithmParameterException(
                        "Unsupported algorithm parameters: " + params);
            }
            if (key instanceof SoftwareKey) {
                Entry e = entryOf(key);
                if (e == null) {
                    throw new android.security.keystore.KeyPermanentlyInvalidatedException();
                }
                if (e.ownerBacked) {
                    abortOwnerOp();
                    ownerActive = true;
                    ownerHandleId = e.handleId;
                    ownerGeneration = e.generation;
                    OwnerOpResult result;
                    try {
                        result = ownerBegin(e.handleId, e.generation, OP_KIND_MAC,
                                algorithm, new byte[0], 0);
                    } catch (IllegalStateException ex) {
                        ownerActive = false;
                        throw new android.security.keystore.KeyPermanentlyInvalidatedException();
                    }
                    if (result.status != KS_OK) {
                        ownerActive = false;
                        try {
                            throwOwnerBeginRefusal(result);
                        } catch (InvalidAlgorithmParameterException ex) {
                            throw new InvalidKeyException(ex.getMessage(), ex);
                        }
                    }
                    if (result.opId == 0) {
                        ownerActive = false;
                        throw new InvalidKeyException("Keystore operation failed");
                    }
                    ownerOpId = result.opId;
                    return;
                }
            }
            abortOwnerOp();
            ownerActive = false;
            Entry e = checkUse(key, KeyPropertiesConstants.PURPOSE_SIGN);
            if (e == null || !"secret".equals(e.type)) {
                throw invalidKeyException(KM_ERROR_INCOMPATIBLE_ALGORITHM,
                        "key is not a secret HMAC key");
            }
            if (!algorithm.equalsIgnoreCase(e.alg)) {
                throw invalidKeyException(KM_ERROR_INCOMPATIBLE_ALGORITHM,
                        "key \"" + ((SoftwareKey) key).alias + "\" algorithm " + e.alg
                                + " cannot perform " + algorithm);
            }
            String implied;
            if ("HmacSHA256".equals(algorithm)) implied = "SHA-256";
            else if ("HmacSHA384".equals(algorithm)) implied = "SHA-384";
            else if ("HmacSHA512".equals(algorithm)) implied = "SHA-512";
            else implied = "SHA-1";
            if (e.digests.length == 0 || !containsIgnoreCase(e.digests, implied)) {
                throw invalidKeyException(KM_ERROR_INCOMPATIBLE_DIGEST,
                        "digest " + implied + " is not permitted for key \""
                                + ((SoftwareKey) key).alias + "\"");
            }
            SecretKey material = materialSecret(key);
            if (material == null) {
                throw new InvalidKeyException("Keystore operation failed");
            }
            target.init(material, null);
        }

        @Override
        protected void engineUpdate(byte input) {
            if (ownerActive) {
                ensureOwnerOp();
                OwnerOpResult result;
                try {
                    result = ownerUpdate(ownerOpId, new byte[] {input}, 0, 1);
                } catch (IllegalStateException ex) {
                    throw new IllegalStateException("Keystore operation failed", ex);
                }
                if (result.status != KS_OK) {
                    throw new IllegalStateException(result.detail == null
                            || result.detail.isEmpty()
                            ? "Keystore operation failed" : result.detail);
                }
                return;
            }
            target.update(input);
        }

        @Override
        protected void engineUpdate(byte[] input, int offset, int len) {
            if (ownerActive) {
                if (len == 0) return;
                ensureOwnerOp();
                OwnerOpResult result;
                try {
                    result = ownerUpdate(ownerOpId, input, offset, len);
                } catch (IllegalStateException ex) {
                    throw new IllegalStateException("Keystore operation failed", ex);
                }
                if (result.status != KS_OK) {
                    throw new IllegalStateException(result.detail == null
                            || result.detail.isEmpty()
                            ? "Keystore operation failed" : result.detail);
                }
                return;
            }
            target.update(input, offset, len);
        }

        @Override
        protected byte[] engineDoFinal() {
            if (ownerActive) {
                ensureOwnerOp();
                long op = ownerOpId;
                ownerOpId = 0;
                OwnerOpResult result;
                try {
                    result = ownerFinish(op, null, 0, 0);
                } catch (IllegalStateException ex) {
                    throw new IllegalStateException("Keystore operation failed", ex);
                }
                if (result.status != KS_OK) {
                    throw new IllegalStateException(result.detail == null
                            || result.detail.isEmpty()
                            ? "Keystore operation failed" : result.detail);
                }
                return result.data;
            }
            return target.doFinal();
        }

        @Override
        protected void engineReset() {
            if (ownerActive) {
                abortOwnerOp();
                return;
            }
            target.reset();
        }
    }

    /** {@code Mac.HmacSHA256} under the guard. */
    public static final class GuardHmacSHA256 extends GuardMac {
        public GuardHmacSHA256() {
            super("HmacSHA256");
        }
    }

    /** {@code Mac.HmacSHA384} under the guard. */
    public static final class GuardHmacSHA384 extends GuardMac {
        public GuardHmacSHA384() {
            super("HmacSHA384");
        }
    }

    /** {@code Mac.HmacSHA512} under the guard. */
    public static final class GuardHmacSHA512 extends GuardMac {
        public GuardHmacSHA512() {
            super("HmacSHA512");
        }
    }

    /** {@code Mac.HmacSHA1} under the guard. */
    public static final class GuardHmacSHA1 extends GuardMac {
        public GuardHmacSHA1() {
            super("HmacSHA1");
        }
    }

    // ------------------------------------------------------- certificate chain

    /**
     * A self-signed X.509 v3 certificate for a generated key pair, DER-encoded
     * and signed with the pair's own private key: the chain shape
     * {@code AndroidKeyStoreSpi} reports for generated keys (one certificate,
     * subject == issuer).
     *
     * <p>DER is built here because this image ships Conscrypt and no
     * BouncyCastle certificate builder (checked: no
     * {@code com/android/org/bouncycastle} in the boot dexes).
     */
    private static byte[] selfSigned(String alias, KeyPair kp) throws Exception {
        boolean ec = "EC".equals(kp.getPrivate().getAlgorithm());
        String sigAlg = ec ? "SHA256withECDSA" : "SHA256withRSA";
        byte[] subject = derName(alias);
        byte[] algorithm = ec ? derAlgorithm("1.2.840.10045.4.3.2", null)
                : derAlgorithm("1.2.840.113549.1.1.11", new byte[] {0x05, 0x00});
        long now = System.currentTimeMillis();
        byte[] validity = derSequence(concat(derUtcTime(new Date(now - 86400000L)),
                derUtcTime(new Date(now + 30L * 365L * 86400000L))));
        byte[] tbs = derSequence(concat(
                derExplicit(0, derInteger(BigInteger.valueOf(2))),
                derInteger(BigInteger.valueOf(System.currentTimeMillis())),
                algorithm,
                subject,
                validity,
                subject,
                derRaw(kp.getPublic().getEncoded())));
        Signature signer = Signature.getInstance(sigAlg);
        signer.initSign(kp.getPrivate());
        signer.update(tbs);
        byte[] signature = signer.sign();
        return derSequence(concat(tbs, algorithm, derRaw(derBitString(signature))));
    }

    private static byte[] derName(String commonName) {
        byte[] cn = derSequence(concat(
                derOid("2.5.4.3"),
                derUtf8(commonName)));
        return derSequence(new byte[][] {derSet(cn)});
    }

    private static byte[] derAlgorithm(String oid, byte[] params) {
        return params == null ? derSequence(new byte[][] {derOid(oid)})
                : derSequence(concat(derOid(oid), params));
    }

    private static byte[] derOid(String oid) {
        String[] parts = oid.split("\\.");
        ByteArrayOutputStream body = new ByteArrayOutputStream();
        body.write(Integer.parseInt(parts[0]) * 40 + Integer.parseInt(parts[1]));
        for (int i = 2; i < parts.length; i++) {
            long v = Long.parseLong(parts[i]);
            int shift = 0;
            long tmp = v;
            while (tmp > 0x7f) {
                tmp >>= 7;
                shift += 7;
            }
            for (int s = shift; s > 0; s -= 7) {
                body.write((int) (((v >> s) & 0x7f) | 0x80));
            }
            body.write((int) (v & 0x7f));
        }
        return derTagged(0x06, body.toByteArray());
    }

    private static byte[] derInteger(BigInteger v) {
        return derTagged(0x02, v.toByteArray());
    }

    private static byte[] derUtf8(String s) {
        try {
            return derTagged(0x0c, s.getBytes("UTF-8"));
        } catch (java.io.UnsupportedEncodingException e) {
            throw new IllegalStateException(e);
        }
    }

    private static byte[] derUtcTime(Date d) {
        java.text.SimpleDateFormat f = new java.text.SimpleDateFormat("yyMMddHHmmss'Z'");
        f.setTimeZone(java.util.TimeZone.getTimeZone("UTC"));
        try {
            return derTagged(0x17, f.format(d).getBytes("US-ASCII"));
        } catch (java.io.UnsupportedEncodingException e) {
            throw new IllegalStateException(e);
        }
    }

    private static byte[] derBitString(byte[] bytes) {
        byte[] body = new byte[bytes.length + 1];
        System.arraycopy(bytes, 0, body, 1, bytes.length);
        return derTagged(0x03, body);
    }

    private static byte[] derExplicit(int tag, byte[] inner) {
        return derTagged(0xa0 + tag, inner);
    }

    private static byte[] derSequence(byte[] body) {
        return derTagged(0x30, body);
    }

    private static byte[] derSequence(byte[][] items) {
        return derTagged(0x30, concat(items));
    }

    private static byte[] derSet(byte[] body) {
        return derTagged(0x31, body);
    }

    private static byte[] derRaw(byte[] encoded) {
        return encoded;
    }

    private static byte[] derTagged(int tag, byte[] body) {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        out.write(tag);
        int len = body.length;
        if (len < 0x80) {
            out.write(len);
        } else if (len < 0x100) {
            out.write(0x81);
            out.write(len);
        } else if (len < 0x10000) {
            out.write(0x82);
            out.write(len >> 8);
            out.write(len & 0xff);
        } else {
            out.write(0x83);
            out.write(len >> 16);
            out.write((len >> 8) & 0xff);
            out.write(len & 0xff);
        }
        out.write(body, 0, body.length);
        return out.toByteArray();
    }

    private static byte[] concat(byte[]... parts) {
        int n = 0;
        for (byte[] p : parts) n += p.length;
        byte[] out = new byte[n];
        int off = 0;
        for (byte[] p : parts) {
            System.arraycopy(p, 0, out, off, p.length);
            off += p.length;
        }
        return out;
    }
}
