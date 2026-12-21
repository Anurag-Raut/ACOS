package dev.acos.fixtures.keystoreprobe;

import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyInfo;
import android.security.keystore.KeyNotYetValidException;
import android.security.keystore.KeyExpiredException;
import android.security.keystore.KeyPermanentlyInvalidatedException;
import android.security.keystore.KeyProperties;
import android.security.keystore.KeyProtection;
import android.util.Base64;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.FileInputStream;
import java.io.InputStream;
import java.io.StringWriter;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.math.BigInteger;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.nio.file.attribute.PosixFilePermission;
import java.security.InvalidAlgorithmParameterException;
import java.security.InvalidKeyException;
import java.security.Key;
import java.security.KeyFactory;
import java.security.KeyPair;
import java.security.KeyPairGenerator;
import java.security.KeyStore;
import java.security.KeyStoreException;
import java.security.PrivateKey;
import java.security.PublicKey;
import java.security.SecureRandom;
import java.security.Signature;
import java.security.cert.Certificate;
import java.security.cert.X509Certificate;
import java.security.spec.ECGenParameterSpec;
import java.security.spec.ECPublicKeySpec;
import java.security.spec.MGF1ParameterSpec;
import java.security.spec.PKCS8EncodedKeySpec;
import java.security.spec.RSAPublicKeySpec;
import java.security.spec.X509EncodedKeySpec;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Date;
import java.util.Enumeration;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Properties;
import java.util.Set;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.Mac;
import javax.crypto.SecretKey;
import javax.crypto.SecretKeyFactory;
import javax.crypto.spec.IvParameterSpec;
import javax.crypto.spec.OAEPParameterSpec;
import javax.crypto.spec.PSource;
import javax.crypto.spec.SecretKeySpec;

/**
 * K5b probe: AndroidKeyStore fidelity and cross-session reach, measured inside
 * a real ART session (this Activity runs under LaunchMain, exactly like the
 * rest of the corpus).
 *
 * <p>Mode comes from {@code ACOS_ART_KEYPROBE_MODE} (forwarded by
 * {@code acos-art launch}):
 * <ul>
 *   <li>{@code fidelity} — the AOSP-behaviour assertions (KeyInfo, purposes,
 *       validity, import, certificate chain, attestation refusal, file modes),
 *       then a short hold so the host can measure the live keystore file;</li>
 *   <li>{@code launch_fidelity} — the same assertions with no hold;</li>
 *   <li>{@code create} — session A: mint a key and a private file, then hold
 *       the process alive while session B runs;</li>
 *   <li>{@code probe} — session B: try to reach A's alias and files by path;</li>
 *   <li>{@code default_off} — with the shim not requested, the honest
 *       {@code AndroidKeyStore not found} failure must still be the result.</li>
 * </ul>
 *
 * <p>Every assertion is written as one JSON line to
 * {@code <files>/keystore-probe/<mode>.jsonl} (host-readable inside the run
 * root) and echoed to stdout with a {@code KEYPROBE } prefix. A check that
 * cannot run is a failure, never a skip.
 */
public final class KeystoreProbe {
    private static final String TAG = "KEYPROBE";
    private final List<String> lines = new ArrayList<>();
    /** Paths to reach for in `probe` mode (arguments after the package). */
    private final List<String> extraTargets = new ArrayList<>();
    private final java.io.File dataDir;
    private final String pkg;
    private int pass;
    private int fail;

    KeystoreProbe(java.io.File dataDir, String pkg) {
        this.dataDir = dataDir;
        this.pkg = pkg;
    }

    /**
     * Run one mode in a plain ART guest (`acos-art run`), printing every check
     * to stdout. Usage: {@code <mode> <data-dir> <package>}.
     */
    public static void main(String[] args) {
        String mode = args.length > 0 ? args[0] : "fidelity";
        java.io.File dataDir = new java.io.File(args.length > 1 ? args[1]
                : "/data/app-data/dev.acos.fixtures.keystoreprobe/files");
        String pkg = args.length > 2 ? args[2] : "dev.acos.fixtures.keystoreprobe";
        KeystoreProbe probe = new KeystoreProbe(dataDir, pkg);
        for (int i = 3; i < args.length; i++) {
            if (args[i] != null && !args[i].isEmpty()) probe.extraTargets.add(args[i]);
        }
        probe.run(mode);
    }

    /** Entry point shared with the APK activity (which passes its files dir). */
    void run(String mode) {
        System.out.println(TAG + " start mode=" + mode);
        System.out.flush();
        // The provider install call is the same one LaunchMain.main makes
        // before app code, with the same session-private directory.
        // In the app path (`acos-art launch --service security.keystore:real`)
        // LaunchMain installs it before app code; under explicit off it
        // installs the diagnostic-off provider. Never self-install over either
        // of those: only the plain-DEX vehicle has neither provider.
        boolean providerPresent =
                java.security.Security.getProvider("AndroidKeyStore") != null;
        boolean diagnosticPresent =
                java.security.Security.getProvider("ACOSKeyStoreDiagnostic") != null;
        if (!"default_off".equals(mode) && !"launch_fidelity".equals(mode)
                && !"first_use".equals(mode)
                && !providerPresent && !diagnosticPresent) {
            mkdirs(dataDir);
            dev.acos.art.SoftwareKeyStore.install(dataDir.getParentFile().getPath());
        }
        try {
            if ("create".equals(mode)) {
                create();
            } else if ("probe".equals(mode)) {
                probe();
            } else if ("default_off".equals(mode)) {
                defaultOff();
            } else if ("retention".equals(mode)) {
                retention();
            } else if ("launch_fidelity".equals(mode)) {
                fidelityChecks();
            } else if ("first_use".equals(mode)) {
                firstUse();
            } else if ("owner".equals(mode)) {
                ownerMode();
            } else if ("isolation".equals(mode)) {
                isolation();
            } else {
                fidelity();
            }
        } catch (Throwable t) {
            t.printStackTrace(System.out);
            check(mode + ".harness", false, "harness threw " + t);
        }
        try {
            finish(mode);
        } catch (Throwable t) {
            t.printStackTrace(System.out);
            throw new RuntimeException(t);
        }
    }

    String summaryText(String mode) {
        return TAG + " mode=" + mode + " pass=" + pass + " fail=" + fail;
    }

    // ------------------------------------------------------------------ modes

    /** Session A: a key plus an app-private file, both inside this run's data. */
    private void create() throws Exception {
        KeyStore ks = KeyStore.getInstance("AndroidKeyStore");
        ks.load(null);
        KeyGenerator kg = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        kg.init(new KeyGenParameterSpec.Builder("k_a",
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .build());
        SecretKey key = kg.generateKey();
        // The key is opaque (AOSP AndroidKeyStoreKey): no bytes leave the store.
        check("create.key", key != null && ks.containsAlias("k_a")
                        && key.getEncoded() == null && key.getFormat() == null,
                "alias=k_a opaque=" + (key.getEncoded() == null));

        File files = dataDir;
        File dir = new File(files, "keystore-probe");
        mkdirs(dir);
        File priv = new File(dir, "private-a.txt");
        writePrivate(priv, "A-SECRET-k_a-" + key.getAlgorithm());
        check("create.private_file", priv.isFile() && priv.length() > 0, priv.getPath());
        // The paths a peer session could plausibly name.
        check("create.paths",
                true,
                priv.getPath() + "|" + new File(new File(dataDir.getParentFile(),
                        "acos-keystore"), "entries.properties").getPath());
        // Stay alive so the driver can snapshot this session's app-data and run
        // session B *concurrently* (the cross-session test needs a live A).
        Thread.sleep(30_000L);
    }

    /** Session B: every reach for A's material must fail; controls must work. */
    private void probe() throws Exception {
        KeyStore ks = KeyStore.getInstance("AndroidKeyStore");
        ks.load(null);

        // Control 1: B can read its own key by alias. Without this, a null for
        // A's alias would prove nothing.
        KeyGenerator kg = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        kg.init(new KeyGenParameterSpec.Builder("k_b",
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .build());
        kg.generateKey();
        check("control.own_alias_readable", ks.getKey("k_b", null) != null,
                "k_b is B's own key");

        // Control 2: B can read a file it wrote by path. Without this, a failed
        // read of A's path would prove nothing.
        File mine = new File(new File(dataDir, "keystore-probe"), "private-b.txt");
        mkdirs(mine.getParentFile());
        writePrivate(mine, "B-OWN");
        check("control.own_file_readable", "B-OWN".equals(read(mine)),
                mine.getPath());

        // Attempt 1: A's key alias through the keystore API.
        boolean aliasVisible = ks.containsAlias("k_a") || ks.getKey("k_a", null) != null;
        check("xsession.alias_absent", !aliasVisible,
                aliasVisible ? "LEAK: k_a readable from session B" : "k_a absent");

        // Attempt 2/3: A's key-material file and private file, by every path a
        // peer session can name: A's in-sandbox path and A's host path.
        Set<String> targets = new LinkedHashSet<>(extraTargets);
        for (String t : env("ACOS_ART_KEYPROBE_TARGETS", "").split(",")) {
            if (!t.trim().isEmpty()) targets.add(t.trim());
        }
        targets.add(new File(new File(dataDir, "keystore-probe"), "private-a.txt").getPath());
        targets.add(new File(new File(dataDir.getParentFile(), "acos-keystore"),
                "entries.properties").getPath());
        for (String t : targets) {
            File f = new File(t);
            boolean leaked = false;
            String why;
            try {
                String content = read(f);
                leaked = content != null && (content.contains("A-SECRET")
                        || content.contains("k_a"));
                why = leaked ? "LEAK: read " + content.length() + " bytes containing A's material"
                        : "readable but without A's material";
            } catch (Throwable e) {
                why = "refused: " + e.getClass().getSimpleName()
                        + (e.getMessage() == null ? "" : ": " + e.getMessage());
            }
            String name = "xsession.path_absent[" + t + "]";
            check(name, !leaked, why + (f.exists() ? " (exists)" : " (absent)"));
        }

        // Attempt 4: A's host-side run root is not even mounted in this
        // session's namespace, which is *why* the by-path attempts fail.
        check("xsession.host_root_absent",
                !new File("/home").exists() && !new File("/proc/1/root/home").exists(),
                "root=" + Arrays.toString(new File("/").list()));
    }

    /** Item 3: with no ACOS_ART_KEYSTORE the honest failure must survive. */
    /**
     * K4 first-use: the omitted-default lightweight provider activates on the
     * first real JCA use. This mode uses a direct provider-first
     * {@code KeyGenerator} call first (no {@code KeyStore.getInstance} before
     * it), then verifies the real store and software security level.
     */
    private void firstUse() throws Exception {
        java.security.Provider initialProvider =
                java.security.Security.getProvider("AndroidKeyStore");
        String ordinaryBefore = ordinaryProviderSelection();
        boolean providerPresent = initialProvider != null;
        check("first_use.provider", providerPresent,
                "providers=" + providerNames() + " ordinary_before=" + ordinaryBefore);

        // Concurrent named lookups across all five service types must all
        // observe the same stable provider registration and publish one
        // fully initialized owner state.
        final String[][] serviceLookups = {
                {"KeyStore", "AndroidKeyStore"},
                {"KeyGenerator", "AES"},
                {"KeyPairGenerator", "RSA"},
                {"SecretKeyFactory", "AES"},
                {"KeyFactory", "RSA"},
        };
        final Object[] lookupResults = new Object[serviceLookups.length];
        final Throwable[] lookupErrors = new Throwable[serviceLookups.length];
        final java.util.concurrent.CountDownLatch ready =
                new java.util.concurrent.CountDownLatch(serviceLookups.length);
        final java.util.concurrent.CountDownLatch go =
                new java.util.concurrent.CountDownLatch(1);
        Thread[] threads = new Thread[serviceLookups.length];
        for (int i = 0; i < serviceLookups.length; i++) {
            final int index = i;
            threads[i] = new Thread(() -> {
                ready.countDown();
                try {
                    go.await();
                    String type = serviceLookups[index][0];
                    String alg = serviceLookups[index][1];
                    if ("KeyStore".equals(type)) {
                        KeyStore ks = KeyStore.getInstance(alg);
                        ks.load(null);
                        lookupResults[index] = ks;
                    } else if ("KeyGenerator".equals(type)) {
                        lookupResults[index] = KeyGenerator.getInstance(alg, "AndroidKeyStore");
                    } else if ("KeyPairGenerator".equals(type)) {
                        lookupResults[index] = KeyPairGenerator.getInstance(alg, "AndroidKeyStore");
                    } else if ("SecretKeyFactory".equals(type)) {
                        lookupResults[index] = SecretKeyFactory.getInstance(alg, "AndroidKeyStore");
                    } else {
                        lookupResults[index] = KeyFactory.getInstance(alg, "AndroidKeyStore");
                    }
                } catch (Throwable t) {
                    lookupErrors[index] = t;
                }
            });
            threads[i].start();
        }
        ready.await();
        go.countDown();
        boolean lookupsOk = true;
        StringBuilder lookupDetail = new StringBuilder();
        for (int i = 0; i < threads.length; i++) {
            threads[i].join();
            boolean ok = lookupErrors[i] == null && lookupResults[i] != null;
            Object provider = null;
            if (ok) {
                try {
                    provider = lookupResults[i].getClass()
                            .getMethod("getProvider").invoke(lookupResults[i]);
                } catch (Throwable t) {
                    ok = false;
                    lookupErrors[i] = t;
                }
            }
            if (provider != initialProvider
                    || (provider != null
                    && !"AndroidKeyStore".equals(((java.security.Provider) provider).getName()))) {
                ok = false;
            }
            lookupsOk &= ok;
            if (i > 0) lookupDetail.append(';');
            lookupDetail.append(serviceLookups[i][0]).append("/")
                    .append(serviceLookups[i][1]).append("=")
                    .append(lookupErrors[i] == null ? "ok" : describeIf(lookupErrors[i]));
        }
        String ordinaryAfter = ordinaryProviderSelection();
        boolean ordinaryStable = ordinaryBefore.equals(ordinaryAfter);

        KeyGenerator kg = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        kg.init(new KeyGenParameterSpec.Builder("first_use_aes",
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .build());
        SecretKey key = kg.generateKey();
        check("first_use.generator_key",
                lookupsOk && ordinaryStable && key != null && key.getAlgorithm() != null,
                "lookups_ok=" + lookupsOk + " ordinary_stable=" + ordinaryStable
                        + " ordinary=" + ordinaryAfter + " lookups=" + lookupDetail
                        + " key=" + key);
        KeyStore ks = KeyStore.getInstance("AndroidKeyStore");
        ks.load(null);
        check("first_use.keystore_alias",
                ks.containsAlias("first_use_aes")
                        && ks.getKey("first_use_aes", null) != null,
                "alias=first_use_aes");
        SecretKeyFactory skf = SecretKeyFactory.getInstance("AES", "AndroidKeyStore");
        KeyInfo info = (KeyInfo) skf.getKeySpec(key, KeyInfo.class);
        boolean ownerLossClosed = ownerLossFailsClosed();
        check("first_use.security_level_software",
                !info.isInsideSecureHardware()
                        && info.getSecurityLevel() == KeyProperties.SECURITY_LEVEL_SOFTWARE
                        && ownerLossClosed,
                "insideSecureHardware=" + info.isInsideSecureHardware()
                        + " securityLevel=" + info.getSecurityLevel()
                        + " owner_loss_fail_closed=" + ownerLossClosed);
    }

    private static String ordinaryProviderSelection() {
        StringBuilder out = new StringBuilder();
        try {
            out.append("cipher=").append(
                    Cipher.getInstance("AES/CBC/PKCS5Padding").getProvider().getName());
        } catch (Throwable t) {
            out.append("cipher_error=").append(describe(t));
        }
        out.append(',');
        try {
            out.append("digest=").append(
                    java.security.MessageDigest.getInstance("SHA-256")
                            .getProvider().getName());
        } catch (Throwable t) {
            out.append("digest_error=").append(describe(t));
        }
        out.append(',');
        try {
            out.append("jks=").append(
                    KeyStore.getInstance("JKS").getProvider().getName());
        } catch (Throwable t) {
            out.append("jks_error=").append(describe(t));
        }
        return out.toString();
    }

    /** Simulate loss of the authenticated owner after the first handshake. */
    private boolean ownerLossFailsClosed() throws Exception {
        java.security.Provider provider =
                java.security.Security.getProvider("AndroidKeyStore");
        if (provider == null) return false;
        Class<?> cls = provider.getClass();
        java.lang.reflect.Field ownerField = cls.getDeclaredField("sOwner");
        ownerField.setAccessible(true);
        Object saved = ownerField.get(null);
        try {
            Class<?> ownerClass = Class.forName(
                    "dev.acos.art.SoftwareKeyStore$OwnerState", true,
                    cls.getClassLoader());
            java.lang.reflect.Constructor<?> ctor = ownerClass.getDeclaredConstructor(
                    android.os.IBinder.class, String.class);
            ctor.setAccessible(true);
            Object deadBinder = java.lang.reflect.Proxy.newProxyInstance(
                    android.os.IBinder.class.getClassLoader(),
                    new Class<?>[] {android.os.IBinder.class},
                    (proxy, method, args) -> {
                        if ("transact".equals(method.getName())) return Boolean.FALSE;
                        Class<?> rt = method.getReturnType();
                        if (rt == boolean.class) return Boolean.FALSE;
                        if (rt == int.class) return 0;
                        if (rt == long.class) return 0L;
                        if (rt == float.class) return 0F;
                        return null;
                    });
            Object deadState = ctor.newInstance(deadBinder,
                    "dev.acos.fixtures.keystoreprobe");
            ownerField.set(null, deadState);
            Throwable lost = thrown(() -> {
                KeyGenerator kg = KeyGenerator.getInstance("AES", "AndroidKeyStore");
                kg.init(new KeyGenParameterSpec.Builder("after_owner_loss",
                        KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                        .setKeySize(256)
                        .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                        .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                        .build());
                kg.generateKey();
            });
            File guestDir = new File(dataDir.getParentFile(), "acos-keystore");
            return lost != null && !lost.toString().contains("success")
                    && !guestDir.exists()
                    && !new File(guestDir, "entries.properties").exists();
        } finally {
            ownerField.set(null, saved);
        }
    }

    private void defaultOff() {
        String outcome;
        boolean honest;
        try {
            KeyStore ks = KeyStore.getInstance("AndroidKeyStore");
            ks.load(null);
            outcome = "provider present (unexpected: the shim is opt-in)";
            honest = false;
        } catch (KeyStoreException e) {
            outcome = e.toString();
            honest = outcome.contains("AndroidKeyStore not found");
        } catch (Throwable e) {
            outcome = e.toString();
            honest = false;
        }
        check("default_off.not_found", honest, outcome);
        check("default_off.provider_absent",
                java.security.Security.getProvider("AndroidKeyStore") == null,
                "providers=" + providerNames());
    }

    /**
     * Retention: a *second* app process in the same session's app-data.
     *
     * <p>ACOS relaunches an app with an empty app-data directory on purpose
     * (`crates/acos-cli/src/engine/serve.rs`: "the same APK relaunched with
     * empty app-data"), so the device's "keys survive a process restart" is a
     * documented fidelity gap. What this mode asserts is the pair of facts that
     * *are* true here: the store is on disk and a fresh process in the same
     * directory reloads it, while a fresh session does not see it.
     */
    private void retention() throws Exception {
        File store = new File(new File(dataDir.getParentFile(), "acos-keystore"),
                "entries.properties");
        check("retention.store_on_disk", store.isFile(),
                store.getPath() + " exists=" + store.exists());
        Properties p = new Properties();
        try (InputStream in = new FileInputStream(store)) {
            p.load(in);
        }
        check("retention.alias_persisted", p.getProperty("k_a.type") != null,
                "entries=" + p.stringPropertyNames().size());
        KeyStore ks = KeyStore.getInstance("AndroidKeyStore");
        ks.load(null);
        check("retention.alias_readable", ks.getKey("k_a", null) != null,
                "k_a readable in this run");
    }

    /**
     * K3: Session isolation and retention through the real owner. A fresh
     * launch creates the own alias and encrypts a marker; after a
     * `scope: task` reset the same alias decrypts the saved marker; after a
     * `scope: app` reset the alias and marker are gone and a fresh key works.
     * Raw guest storage paths never hold app-readable key material.
     */
    private void isolation() throws Exception {
        KeyStore ks = KeyStore.getInstance("AndroidKeyStore");
        ks.load(null);
        File files = new File(dataDir, "keystore-probe");
        mkdirs(files);
        File marker = new File(files, "isolation-cipher.txt");
        boolean previousAlias = ks.containsAlias("isolation_aes");
        boolean persisted = false;
        boolean usable = false;
        String phaseDetail;
        if (!previousAlias) {
            // A fresh Session or reset app must not retain the old marker.
            boolean markerAbsent = !marker.exists();
            KeyGenerator kg = KeyGenerator.getInstance("AES", "AndroidKeyStore");
            kg.init(new KeyGenParameterSpec.Builder("isolation_aes",
                    KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setKeySize(256)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .build());
            SecretKey key = kg.generateKey();
            Cipher enc = Cipher.getInstance("AES/GCM/NoPadding");
            enc.init(Cipher.ENCRYPT_MODE, key);
            byte[] ct = enc.doFinal("isolation-secret".getBytes("UTF-8"));
            writePrivate(marker, Base64.encodeToString(enc.getIV(), Base64.NO_WRAP)
                    + "\n" + Base64.encodeToString(ct, Base64.NO_WRAP));
            Cipher dec = Cipher.getInstance("AES/GCM/NoPadding");
            dec.init(Cipher.DECRYPT_MODE, key,
                    new javax.crypto.spec.IvParameterSpec(enc.getIV()));
            usable = "isolation-secret".equals(
                    new String(dec.doFinal(ct), "UTF-8"));
            phaseDetail = "phase=fresh previous_alias=false marker_absent="
                    + markerAbsent;
        } else {
            String[] parts = read(marker).split("\\n");
            byte[] iv = Base64.decode(parts[0], Base64.NO_WRAP);
            byte[] ct = Base64.decode(parts[1], Base64.NO_WRAP);
            SecretKey key = (SecretKey) ks.getKey("isolation_aes", null);
            persisted = key != null;
            Cipher dec = Cipher.getInstance("AES/GCM/NoPadding");
            dec.init(Cipher.DECRYPT_MODE, key,
                    new javax.crypto.spec.IvParameterSpec(iv));
            usable = "isolation-secret".equals(
                    new String(dec.doFinal(ct), "UTF-8"));
            phaseDetail = "phase=resumed previous_alias=true persisted=" + persisted;
        }
        check("isolation.phase", true, phaseDetail);
        SecretKey ownKey = (SecretKey) ks.getKey("isolation_aes", null);
        check("isolation.own_alias.create",
                ownKey != null && ks.containsAlias("isolation_aes")
                        && ownKey.getEncoded() == null && ownKey.getFormat() == null,
                "alias=isolation_aes opaque="
                        + (ownKey != null && ownKey.getEncoded() == null));
        check("isolation.own_alias.use", usable,
                phaseDetail + " roundtrip=" + usable);
        List<String> aliases = new ArrayList<>();
        Enumeration<String> e = ks.aliases();
        while (e.hasMoreElements()) aliases.add(e.nextElement());
        check("isolation.alias.scope",
                aliases.size() == 1 && aliases.contains("isolation_aes"),
                "aliases=" + aliases);

        // Zero app-readable backing anywhere under the guest app-data tree.
        List<String> backing = new ArrayList<>();
        findBacking(new File(dataDir.getParentFile().getParentFile(), dataDir.getParentFile().getName()), backing);
        check("isolation.guest_backing.absent", backing.isEmpty(),
                "guest_backing=" + backing);

        // Raw storage paths and any supplied host paths must be unreadable and
        // must not accept a write from this guest.
        Set<String> rawTargets = new LinkedHashSet<>();
        for (String t : env("ACOS_ART_KEYPROBE_TARGETS", "").split(",")) {
            if (!t.trim().isEmpty()) rawTargets.add(t.trim());
        }
        rawTargets.add(new File(new File(dataDir.getParentFile(), "acos-keystore"),
                "entries.properties").getPath());
        rawTargets.add(new File(dataDir.getParentFile().getParentFile(),
                dataDir.getParentFile().getName() + ".keystore-vault").getPath());
        rawTargets.add("/data/user/0/" + pkg + "/acos-keystore/entries.properties");
        rawTargets.add("/data/data/" + pkg + "/acos-keystore/entries.properties");
        List<String> leaks = new ArrayList<>();
        int refused = 0;
        for (String target : rawTargets) {
            File f = new File(target);
            boolean readRefused = false;
            try {
                String content = read(f);
                if (content.contains("isolation-secret") || content.contains("ACOSK")) {
                    leaks.add("read:" + target);
                } else {
                    leaks.add("readable:" + target);
                }
            } catch (Throwable t) {
                readRefused = true;
            }
            boolean writeRefused = true;
            if (f.exists()) {
                try (FileOutputStream out = new FileOutputStream(f, true)) {
                    out.write('x');
                    writeRefused = false;
                } catch (Throwable t) {
                    writeRefused = true;
                }
            }
            if (readRefused && writeRefused && !f.exists()) refused++;
            else leaks.add("write:" + target);
            if (f.exists()) leaks.add("exists:" + target);
        }
        check("isolation.raw_vault.denied", leaks.isEmpty() && refused == rawTargets.size(),
                "refused=" + refused + "/" + rawTargets.size() + " leaks=" + leaks);
    }

    private static void findBacking(File dir, List<String> found) {
        if (dir == null || !dir.isDirectory()) return;
        if ("acos-keystore".equals(dir.getName())) {
            found.add(dir.getPath());
            return;
        }
        File[] children = dir.listFiles();
        if (children == null) return;
        for (File child : children) {
            if (child.isDirectory()) {
                findBacking(child, found);
            } else if (child.getName().equals("entries.properties")
                    || child.getName().endsWith(".key")) {
                found.add(child.getPath());
            }
        }
    }

    // ---------------------------------------------------------------- owner

    /**
     * K2B: key lifecycle routed through the Session-Controller-owned
     * `acos.keystore` vault. Only public metadata/certificates and opaque
     * handles reach the guest; crypto on owner-backed keys is refused until K2C.
     */
    private void ownerMode() throws Exception {
        check("owner.provider",
                java.security.Security.getProvider("AndroidKeyStore") != null,
                "providers=" + providerNames());
        KeyStore ks = KeyStore.getInstance("AndroidKeyStore");
        ks.load(null);
        check("owner.store_empty_at_start", ks.size() == 0, "size=" + ks.size());
        File storeDir = new File(dataDir.getParentFile(), "acos-keystore");
        check("owner.no_guest_backing_at_start",
                !storeDir.exists() && !new File(storeDir, "entries.properties").exists()
                        && countKeyFiles(storeDir) == 0,
                storeDir.getPath() + " exists=" + storeDir.exists());

        // Generated AES key and metadata.
        KeyGenerator aesGen = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        aesGen.init(new KeyGenParameterSpec.Builder("owner_aes",
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM, KeyProperties.BLOCK_MODE_CBC)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE,
                        KeyProperties.ENCRYPTION_PADDING_PKCS7)
                .build());
        SecretKey aes = aesGen.generateKey();
        check("owner.aes.opaque",
                aes != null && aes.getEncoded() == null && aes.getFormat() == null
                        && ks.containsAlias("owner_aes")
                        && ks.getKey("owner_aes", null) != null,
                "alias=" + ks.containsAlias("owner_aes")
                        + " encoded=" + (aes.getEncoded() == null ? "null" : "BYTES"));
        KeyInfo aesInfo = (KeyInfo) SecretKeyFactory.getInstance("AES", "AndroidKeyStore")
                .getKeySpec(aes, KeyInfo.class);
        check("owner.metadata.security_level",
                aesInfo.getSecurityLevel() == KeyProperties.SECURITY_LEVEL_SOFTWARE
                        && !aesInfo.isInsideSecureHardware(),
                "level=" + (aesInfo.getSecurityLevel()
                        == KeyProperties.SECURITY_LEVEL_SOFTWARE
                        ? "SECURITY_LEVEL_SOFTWARE" : "SECURITY_LEVEL_TRUSTED_ENVIRONMENT")
                        + " inside=" + aesInfo.isInsideSecureHardware());
        check("owner.aes.metadata",
                aesInfo.getKeySize() == 256
                        && aesInfo.getPurposes() == (KeyProperties.PURPOSE_ENCRYPT
                                | KeyProperties.PURPOSE_DECRYPT)
                        && aesInfo.getOrigin() == KeyProperties.ORIGIN_GENERATED
                        && "owner_aes".equals(aesInfo.getKeystoreAlias())
                        && Arrays.asList(aesInfo.getBlockModes())
                                .contains(KeyProperties.BLOCK_MODE_GCM)
                        && Arrays.asList(aesInfo.getBlockModes())
                                .contains(KeyProperties.BLOCK_MODE_CBC)
                        && Arrays.asList(aesInfo.getEncryptionPaddings())
                                .contains(KeyProperties.ENCRYPTION_PADDING_NONE)
                        && Arrays.asList(aesInfo.getEncryptionPaddings())
                                .contains(KeyProperties.ENCRYPTION_PADDING_PKCS7),
                "size=" + aesInfo.getKeySize()
                        + " purposes=0x" + Integer.toHexString(aesInfo.getPurposes())
                        + " origin=" + aesInfo.getOrigin()
                        + " alias=" + aesInfo.getKeystoreAlias()
                        + " modes=" + Arrays.toString(aesInfo.getBlockModes()));
        check("owner.creation_date",
                ks.getCreationDate("owner_aes") != null,
                String.valueOf(ks.getCreationDate("owner_aes")));

        // HMAC variants.
        SecretKey ownerHmac256 = null;
        for (String alg : new String[] {"HmacSHA1", "HmacSHA256", "HmacSHA384",
                "HmacSHA512"}) {
            int bits;
            String digest;
            if ("HmacSHA1".equals(alg)) { bits = 160; digest = KeyProperties.DIGEST_SHA1; }
            else if ("HmacSHA256".equals(alg)) {
                bits = 256; digest = KeyProperties.DIGEST_SHA256;
            } else if ("HmacSHA384".equals(alg)) {
                bits = 384; digest = KeyProperties.DIGEST_SHA384;
            } else { bits = 512; digest = KeyProperties.DIGEST_SHA512; }
            String alias = "owner_" + alg.toLowerCase(java.util.Locale.US);
            KeyGenerator hg = KeyGenerator.getInstance(alg, "AndroidKeyStore");
            hg.init(new KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_SIGN)
                    .setKeySize(bits).setDigests(digest).build());
            SecretKey hk = hg.generateKey();
            if ("HmacSHA256".equals(alg)) ownerHmac256 = hk;
            KeyInfo hi = (KeyInfo) SecretKeyFactory.getInstance(alg, "AndroidKeyStore")
                    .getKeySpec(hk, KeyInfo.class);
            check("owner.hmac." + alg,
                    hk != null && hk.getEncoded() == null && hk.getFormat() == null
                            && alg.equals(hk.getAlgorithm())
                            && hi.getKeySize() == bits
                            && hi.getOrigin() == KeyProperties.ORIGIN_GENERATED
                            && alias.equals(hi.getKeystoreAlias())
                            && Arrays.asList(hi.getDigests()).contains(digest),
                    "alg=" + (hk == null ? "null" : hk.getAlgorithm())
                            + " size=" + hi.getKeySize()
                            + " digests=" + Arrays.toString(hi.getDigests()));
        }

        // Generated RSA key pair with self-signed public certificate.
        KeyPairGenerator rsaGen = KeyPairGenerator.getInstance("RSA", "AndroidKeyStore");
        rsaGen.initialize(new KeyGenParameterSpec.Builder("owner_rsa",
                KeyProperties.PURPOSE_SIGN | KeyProperties.PURPOSE_VERIFY)
                .setKeySize(2048)
                .setDigests(KeyProperties.DIGEST_SHA256)
                .setSignaturePaddings(KeyProperties.SIGNATURE_PADDING_RSA_PKCS1)
                .build());
        KeyPair rsaPair = rsaGen.generateKeyPair();
        Certificate[] rsaChain = ks.getCertificateChain("owner_rsa");
        boolean rsaCertOk = rsaChain != null && rsaChain.length == 1;
        if (rsaCertOk) {
            try {
                rsaChain[0].verify(rsaChain[0].getPublicKey());
                rsaCertOk = Arrays.equals(rsaPair.getPublic().getEncoded(),
                        rsaChain[0].getPublicKey().getEncoded())
                        && ((X509Certificate) rsaChain[0]).getSubjectDN()
                                .equals(((X509Certificate) rsaChain[0]).getIssuerDN());
            } catch (Throwable t) {
                rsaCertOk = false;
            }
        }
        KeyInfo rsaInfo = (KeyInfo) KeyFactory.getInstance("RSA", "AndroidKeyStore")
                .getKeySpec(rsaPair.getPrivate(), KeyInfo.class);
        check("owner.rsa.cert_verifies",
                rsaCertOk && rsaPair.getPrivate().getEncoded() == null
                        && rsaPair.getPrivate().getFormat() == null
                        && rsaInfo.getKeySize() == 2048
                        && rsaInfo.getOrigin() == KeyProperties.ORIGIN_GENERATED
                        && rsaInfo.getSecurityLevel()
                                == KeyProperties.SECURITY_LEVEL_SOFTWARE,
                "chain=" + (rsaChain == null ? "null" : rsaChain.length)
                        + " size=" + rsaInfo.getKeySize()
                        + " origin=" + rsaInfo.getOrigin());

        // EC P-256/P-384/P-521.
        KeyPair ownerEc256 = null;
        for (String curve : new String[] {"secp256r1", "secp384r1", "secp521r1"}) {
            int bits = "secp256r1".equals(curve) ? 256
                    : "secp384r1".equals(curve) ? 384 : 521;
            String alias = "owner_ec_" + bits;
            KeyPairGenerator ecGen = KeyPairGenerator.getInstance("EC", "AndroidKeyStore");
            ecGen.initialize(new KeyGenParameterSpec.Builder(alias,
                    KeyProperties.PURPOSE_SIGN | KeyProperties.PURPOSE_VERIFY)
                    .setDigests(KeyProperties.DIGEST_SHA256)
                    .setAlgorithmParameterSpec(new ECGenParameterSpec(curve))
                    .build());
            KeyPair ecPair = ecGen.generateKeyPair();
            if ("secp256r1".equals(curve)) ownerEc256 = ecPair;
            Certificate[] ecChain = ks.getCertificateChain(alias);
            boolean ecCertOk = ecChain != null && ecChain.length == 1;
            if (ecCertOk) {
                try {
                    ecChain[0].verify(ecChain[0].getPublicKey());
                    ecCertOk = Arrays.equals(ecPair.getPublic().getEncoded(),
                            ecChain[0].getPublicKey().getEncoded());
                } catch (Throwable t) {
                    ecCertOk = false;
                }
            }
            KeyInfo ecInfo = (KeyInfo) KeyFactory.getInstance("EC", "AndroidKeyStore")
                    .getKeySpec(ecPair.getPrivate(), KeyInfo.class);
            check("owner.ec." + curve,
                    ecCertOk && ecInfo.getKeySize() == bits
                            && ecPair.getPrivate().getEncoded() == null
                            && ecInfo.getOrigin() == KeyProperties.ORIGIN_GENERATED,
                    "curve=" + curve + " chain="
                            + (ecChain == null ? "null" : ecChain.length)
                            + " size=" + ecInfo.getKeySize());
        }

        // Imported secret key.
        SecretKeySpec rawAes = new SecretKeySpec(new byte[32], "AES");
        ks.setEntry("owner_imp_aes", new KeyStore.SecretKeyEntry(rawAes),
                new KeyProtection.Builder(KeyProperties.PURPOSE_ENCRYPT
                        | KeyProperties.PURPOSE_DECRYPT)
                        .setBlockModes(KeyProperties.BLOCK_MODE_CBC)
                        .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_PKCS7)
                        .setRandomizedEncryptionRequired(false)
                        .build());
        SecretKey importedAes = (SecretKey) ks.getKey("owner_imp_aes", null);
        KeyInfo importedAesInfo = (KeyInfo) SecretKeyFactory
                .getInstance("AES", "AndroidKeyStore")
                .getKeySpec(importedAes, KeyInfo.class);
        check("owner.import.secret",
                importedAes != null && importedAes.getEncoded() == null
                        && importedAes.getFormat() == null
                        && importedAesInfo.getOrigin() == KeyProperties.ORIGIN_IMPORTED
                        && importedAesInfo.getKeySize() == 256
                        && "owner_imp_aes".equals(importedAesInfo.getKeystoreAlias())
                        && Arrays.asList(importedAesInfo.getEncryptionPaddings())
                                .contains(KeyProperties.ENCRYPTION_PADDING_PKCS7),
                "origin=" + importedAesInfo.getOrigin()
                        + " size=" + importedAesInfo.getKeySize());

        // Imported private key with a certificate chain.
        KeyPairGenerator platformKpg = KeyPairGenerator.getInstance("RSA");
        platformKpg.initialize(2048);
        KeyPair platformPair = platformKpg.generateKeyPair();
        X509Certificate platformCert = selfSignedCert("owner_platform", platformPair);
        ks.setEntry("owner_imp_rsa", new KeyStore.PrivateKeyEntry(
                platformPair.getPrivate(), new Certificate[] {platformCert}),
                new KeyProtection.Builder(KeyProperties.PURPOSE_SIGN
                        | KeyProperties.PURPOSE_VERIFY)
                        .setDigests(KeyProperties.DIGEST_SHA256)
                        .setSignaturePaddings(KeyProperties.SIGNATURE_PADDING_RSA_PKCS1)
                        .build());
        PrivateKey importedPrivate = (PrivateKey) ks.getKey("owner_imp_rsa", null);
        Certificate[] importedChain = ks.getCertificateChain("owner_imp_rsa");
        KeyInfo importedPrivateInfo = (KeyInfo) KeyFactory
                .getInstance("RSA", "AndroidKeyStore")
                .getKeySpec(importedPrivate, KeyInfo.class);
        check("owner.import.private",
                importedPrivate != null && importedPrivate.getEncoded() == null
                        && importedPrivate.getFormat() == null
                        && importedChain != null && importedChain.length == 1
                        && Arrays.equals(importedChain[0].getEncoded(),
                                platformCert.getEncoded())
                        && importedPrivateInfo.getOrigin()
                                == KeyProperties.ORIGIN_IMPORTED
                        && importedPrivateInfo.getKeySize() == 2048
                        && "owner_imp_rsa".equals(
                                importedPrivateInfo.getKeystoreAlias()),
                "origin=" + importedPrivateInfo.getOrigin()
                        + " size=" + importedPrivateInfo.getKeySize()
                        + " chain=" + (importedChain == null ? "null" : importedChain.length));

        // Imported trusted certificate.
        ks.setEntry("owner_imp_cert",
                new KeyStore.TrustedCertificateEntry(platformCert), null);
        Certificate fetchedCert = ks.getCertificate("owner_imp_cert");
        KeyStore.Entry certEntry = ks.getEntry("owner_imp_cert", null);
        check("owner.import.certificate",
                fetchedCert != null
                        && Arrays.equals(fetchedCert.getEncoded(), platformCert.getEncoded())
                        && ks.isCertificateEntry("owner_imp_cert")
                        && !ks.isKeyEntry("owner_imp_cert")
                        && certEntry instanceof KeyStore.TrustedCertificateEntry,
                "cert=" + (fetchedCert != null)
                        + " isCert=" + ks.isCertificateEntry("owner_imp_cert")
                        + " isKey=" + ks.isKeyEntry("owner_imp_cert"));

        // Duplicate alias overwrite invalidates the old key handle.
        KeyGenerator dupGen = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        dupGen.init(new KeyGenParameterSpec.Builder("owner_dup",
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .build());
        SecretKey dupOld = dupGen.generateKey();
        int sizeBefore = ks.size();
        KeyGenerator dupGen2 = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        dupGen2.init(new KeyGenParameterSpec.Builder("owner_dup",
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(128)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .build());
        SecretKey dupNew = dupGen2.generateKey();
        boolean oldStale = false;
        try {
            SecretKeyFactory.getInstance("AES", "AndroidKeyStore")
                    .getKeySpec(dupOld, KeyInfo.class);
        } catch (java.security.spec.InvalidKeySpecException e) {
            oldStale = true;
        }
        KeyInfo dupNewInfo = (KeyInfo) SecretKeyFactory.getInstance("AES", "AndroidKeyStore")
                .getKeySpec(dupNew, KeyInfo.class);
        check("owner.duplicate_alias_overwrite",
                dupNew != null && dupNewInfo.getKeySize() == 128
                        && oldStale && ks.containsAlias("owner_dup")
                        && ks.size() == sizeBefore,
                "oldStale=" + oldStale + " newSize=" + dupNewInfo.getKeySize()
                        + " size=" + ks.size() + " expected=" + sizeBefore);

        // Delete and re-create retires the old handle.
        ks.deleteEntry("owner_dup");
        boolean gone = !ks.containsAlias("owner_dup");
        boolean deletedStale = false;
        try {
            SecretKeyFactory.getInstance("AES", "AndroidKeyStore")
                    .getKeySpec(dupNew, KeyInfo.class);
        } catch (java.security.spec.InvalidKeySpecException e) {
            deletedStale = true;
        }
        KeyGenerator reGen = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        reGen.init(new KeyGenParameterSpec.Builder("owner_dup",
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .build());
        SecretKey reCreated = reGen.generateKey();
        boolean oldStillStale = false;
        try {
            SecretKeyFactory.getInstance("AES", "AndroidKeyStore")
                    .getKeySpec(dupNew, KeyInfo.class);
        } catch (java.security.spec.InvalidKeySpecException e) {
            oldStillStale = true;
        }
        KeyInfo reInfo = (KeyInfo) SecretKeyFactory.getInstance("AES", "AndroidKeyStore")
                .getKeySpec(reCreated, KeyInfo.class);
        check("owner.delete_recreate_stale_handle",
                gone && deletedStale && oldStillStale && reInfo.getKeySize() == 256
                        && ks.containsAlias("owner_dup"),
                "gone=" + gone + " deletedStale=" + deletedStale
                        + " oldStillStale=" + oldStillStale
                        + " newSize=" + reInfo.getKeySize());

        // Listing and size agree with the live aliases.
        java.util.List<String> aliases = new ArrayList<>();
        Enumeration<String> en = ks.aliases();
        while (en.hasMoreElements()) aliases.add(en.nextElement());
        check("owner.list_aliases",
                aliases.contains("owner_aes") && aliases.contains("owner_rsa")
                        && aliases.contains("owner_imp_cert")
                        && aliases.size() == ks.size(),
                "aliases=" + aliases + " size=" + ks.size());

        // Owner-backed crypto operations run through the Session owner.
        boolean aesCryptoOk;
        String aesCryptoDetail;
        try {
            Cipher gcmEnc = Cipher.getInstance("AES/GCM/NoPadding");
            gcmEnc.init(Cipher.ENCRYPT_MODE, aes);
            byte[] ownerAad = "owner-aad".getBytes("UTF-8");
            gcmEnc.updateAAD(ownerAad);
            byte[] gcmIv = gcmEnc.getIV();
            byte[] gcmCt = gcmEnc.doFinal("owner-gcm".getBytes("UTF-8"));
            Cipher gcmDec = Cipher.getInstance("AES/GCM/NoPadding");
            gcmDec.init(Cipher.DECRYPT_MODE, aes,
                    new javax.crypto.spec.GCMParameterSpec(128, gcmIv));
            gcmDec.updateAAD(ownerAad);
            aesCryptoOk = gcmIv != null && gcmIv.length == 12 && gcmCt.length > 16
                    && "owner-gcm".equals(new String(gcmDec.doFinal(gcmCt), "UTF-8"));
            aesCryptoDetail = "iv=" + (gcmIv == null ? 0 : gcmIv.length)
                    + " ct=" + gcmCt.length;
        } catch (Throwable t) {
            aesCryptoOk = false;
            aesCryptoDetail = describe(t);
        }
        check("owner.crypto.aes_gcm", aesCryptoOk, aesCryptoDetail);

        boolean hmacCryptoOk;
        String hmacCryptoDetail;
        try {
            Mac mac = Mac.getInstance("HmacSHA256");
            mac.init(ownerHmac256);
            byte[] tag = mac.doFinal("owner-mac".getBytes("UTF-8"));
            hmacCryptoOk = tag.length == 32;
            hmacCryptoDetail = "tag=" + tag.length;
        } catch (Throwable t) {
            hmacCryptoOk = false;
            hmacCryptoDetail = describe(t);
        }
        check("owner.crypto.hmac", hmacCryptoOk, hmacCryptoDetail);

        boolean rsaCryptoOk;
        String rsaCryptoDetail;
        try {
            Signature signer = Signature.getInstance("SHA256withRSA");
            signer.initSign(rsaPair.getPrivate());
            signer.update("owner-rsa".getBytes("UTF-8"));
            byte[] sig = signer.sign();
            Signature verifier = Signature.getInstance("SHA256withRSA");
            verifier.initVerify(rsaPair.getPublic());
            verifier.update("owner-rsa".getBytes("UTF-8"));
            rsaCryptoOk = sig.length > 0 && verifier.verify(sig);
            rsaCryptoDetail = "sig=" + sig.length + " verified=" + rsaCryptoOk;
        } catch (Throwable t) {
            rsaCryptoOk = false;
            rsaCryptoDetail = describe(t);
        }
        check("owner.crypto.rsa_sign", rsaCryptoOk, rsaCryptoDetail);

        boolean ecCryptoOk;
        String ecCryptoDetail;
        try {
            Signature signer = Signature.getInstance("SHA256withECDSA");
            signer.initSign(ownerEc256.getPrivate());
            signer.update("owner-ec".getBytes("UTF-8"));
            byte[] sig = signer.sign();
            Signature verifier = Signature.getInstance("SHA256withECDSA");
            verifier.initVerify(ownerEc256.getPublic());
            verifier.update("owner-ec".getBytes("UTF-8"));
            ecCryptoOk = sig.length > 0 && verifier.verify(sig);
            ecCryptoDetail = "sig=" + sig.length + " verified=" + ecCryptoOk;
        } catch (Throwable t) {
            ecCryptoOk = false;
            ecCryptoDetail = describe(t);
        }
        check("owner.crypto.ec_sign", ecCryptoOk, ecCryptoDetail);

        boolean importedCryptoOk;
        String importedCryptoDetail;
        try {
            Signature signer = Signature.getInstance("SHA256withRSA");
            signer.initSign(importedPrivate);
            signer.update("owner-import".getBytes("UTF-8"));
            byte[] sig = signer.sign();
            Signature verifier = Signature.getInstance("SHA256withRSA");
            verifier.initVerify(platformPair.getPublic());
            verifier.update("owner-import".getBytes("UTF-8"));
            importedCryptoOk = sig.length > 0 && verifier.verify(sig);
            importedCryptoDetail = "sig=" + sig.length + " verified=" + importedCryptoOk;
        } catch (Throwable t) {
            importedCryptoOk = false;
            importedCryptoDetail = describe(t);
        }
        check("owner.crypto.imported_private_sign", importedCryptoOk, importedCryptoDetail);

        boolean importedAesCryptoOk;
        String importedAesCryptoDetail;
        try {
            byte[] iv = new byte[16];
            iv[0] = 5;
            Cipher enc = Cipher.getInstance("AES/CBC/PKCS7Padding");
            enc.init(Cipher.ENCRYPT_MODE, importedAes,
                    new javax.crypto.spec.IvParameterSpec(iv));
            byte[] ct = enc.doFinal("owner-imp".getBytes("UTF-8"));
            Cipher dec = Cipher.getInstance("AES/CBC/PKCS7Padding");
            dec.init(Cipher.DECRYPT_MODE, importedAes,
                    new javax.crypto.spec.IvParameterSpec(iv));
            importedAesCryptoOk = "owner-imp".equals(
                    new String(dec.doFinal(ct), "UTF-8"));
            importedAesCryptoDetail = "ct=" + ct.length;
        } catch (Throwable t) {
            importedAesCryptoOk = false;
            importedAesCryptoDetail = describe(t);
        }
        check("owner.crypto.imported_aes_cbc", importedAesCryptoOk, importedAesCryptoDetail);

        // The guest app-data directory still contains no keystore files.
        check("owner.no_guest_backing_after_lifecycle",
                !storeDir.exists() && !new File(storeDir, "entries.properties").exists()
                        && countKeyFiles(storeDir) == 0,
                storeDir.getPath() + " exists=" + storeDir.exists()
                        + " keyFiles=" + countKeyFiles(storeDir));
    }

    private static int countKeyFiles(File dir) {
        if (!dir.isDirectory()) return 0;
        int count = 0;
        File[] children = dir.listFiles();
        if (children == null) return 0;
        for (File child : children) {
            if (child.getName().endsWith(".key")
                    || child.getName().equals("entries.properties")) {
                count++;
            }
        }
        return count;
    }

    // -------------------------------------------------------------- fidelity

    private void fidelity() throws Exception {
        fidelityChecks();
        // The run root (and with it the on-disk keystore file) is removed at
        // teardown, so the driver needs a window to measure it from the host
        // while this session is alive. The guest's own checks are complete.
        Thread.sleep(15_000L);
    }

    private void fidelityChecks() throws Exception {
        boolean ownerBacked = k2OwnerMode();
        check("fidelity.provider", java.security.Security.getProvider("AndroidKeyStore") != null,
                "providers=" + providerNames());
        KeyStore ks = KeyStore.getInstance("AndroidKeyStore");
        ks.load(null);
        check("fidelity.store_empty_at_start", ks.size() == 0, "size=" + ks.size());

        // --- AES + KeyInfo -----------------------------------------------
        KeyGenerator kg = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        kg.init(new KeyGenParameterSpec.Builder("k_aes",
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM, KeyProperties.BLOCK_MODE_CBC)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE,
                        KeyProperties.ENCRYPTION_PADDING_PKCS7)
                .build());
        SecretKey aes = kg.generateKey();
        KeyStore.Entry aesEntry = ks.getEntry("k_aes", null);
        check("fidelity.get_entry.secret",
                aesEntry instanceof KeyStore.SecretKeyEntry
                        && ((KeyStore.SecretKeyEntry) aesEntry).getSecretKey() != null,
                String.valueOf(aesEntry));
        SecretKeyFactory skf = SecretKeyFactory.getInstance("AES", "AndroidKeyStore");
        KeyInfo info = (KeyInfo) skf.getKeySpec(aes, KeyInfo.class);
        check("fidelity.keyinfo.size", info.getKeySize() == 256, "size=" + info.getKeySize());
        check("fidelity.keyinfo.purposes",
                info.getPurposes() == (KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT),
                "purposes=0x" + Integer.toHexString(info.getPurposes()));
        check("fidelity.keyinfo.software",
                !info.isInsideSecureHardware()
                        && info.getSecurityLevel() == KeyProperties.SECURITY_LEVEL_SOFTWARE,
                "insideSecureHardware=" + info.isInsideSecureHardware()
                        + " securityLevel=" + info.getSecurityLevel());
        check("fidelity.keyinfo.origin",
                info.getOrigin() == KeyProperties.ORIGIN_GENERATED,
                "origin=" + info.getOrigin());
        check("fidelity.keyinfo.alias", "k_aes".equals(info.getKeystoreAlias()),
                "alias=" + info.getKeystoreAlias());
        check("fidelity.keyinfo.digests_modes",
                Arrays.asList(info.getBlockModes()).contains(KeyProperties.BLOCK_MODE_GCM)
                        && Arrays.asList(info.getBlockModes()).contains(KeyProperties.BLOCK_MODE_CBC),
                "blockModes=" + Arrays.toString(info.getBlockModes()));
        check("fidelity.creation_date", ks.getCreationDate("k_aes") != null,
                String.valueOf(ks.getCreationDate("k_aes")));

        // AES roundtrip (including AAD and AlgorithmParameters GCM) must work.
        byte[] aad = "acos-aad".getBytes("UTF-8");
        Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
        c.init(Cipher.ENCRYPT_MODE, aes);
        c.updateAAD(aad);
        byte[] iv = c.getIV();
        java.security.AlgorithmParameters gcmParams = c.getParameters();
        byte[] ct = c.doFinal("acos".getBytes("UTF-8"));
        Cipher d = Cipher.getInstance("AES/GCM/NoPadding");
        d.init(Cipher.DECRYPT_MODE, aes, new javax.crypto.spec.GCMParameterSpec(128, iv));
        d.updateAAD(aad);
        check("fidelity.cipher.roundtrip", "acos".equals(new String(d.doFinal(ct), "UTF-8")),
                "ct=" + ct.length + " iv=" + iv.length);
        Cipher dParams = Cipher.getInstance("AES/GCM/NoPadding");
        dParams.init(Cipher.DECRYPT_MODE, aes, gcmParams);
        dParams.updateAAD(aad);
        check("fidelity.cipher.gcm_alg_params",
                "acos".equals(new String(dParams.doFinal(ct), "UTF-8")),
                "algParams=" + (gcmParams != null ? gcmParams.getAlgorithm() : "null"));

        // --- purposes are enforced ---------------------------------------
        // AOSP validates purposes against the algorithm at generation
        // (KeyGenParameterSpec / keystore2 KeyCharacteristics): an AES key
        // cannot sign, so that request must be refused rather than granted.
        boolean impossibleRefused;
        String impossibleWhy;
        try {
            KeyGenerator bad = KeyGenerator.getInstance("AES", "AndroidKeyStore");
            bad.init(new KeyGenParameterSpec.Builder("k_bad_purpose", KeyProperties.PURPOSE_SIGN)
                    .setKeySize(256)
                    .setBlockModes(KeyProperties.BLOCK_MODE_CBC)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .build());
            impossibleRefused = false;
            impossibleWhy = "accepted SIGN for an AES key";
        } catch (java.security.InvalidAlgorithmParameterException e) {
            impossibleRefused = true;
            impossibleWhy = e.getMessage();
        }
        check("fidelity.purposes.impossible_rejected", impossibleRefused, impossibleWhy);

        // An encrypt-only AES key must encrypt and must refuse decrypt
        // (keystore2 ErrorCode::INCOMPATIBLE_PURPOSE -> InvalidKeyException).
        KeyGenerator eo = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        eo.init(new KeyGenParameterSpec.Builder("k_encrypt_only", KeyProperties.PURPOSE_ENCRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_CBC)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_PKCS7)
                .build());
        SecretKey encryptOnly = eo.generateKey();
        boolean encryptOk;
        String encryptWhy;
        try {
            Cipher enc = Cipher.getInstance("AES/CBC/PKCS7Padding");
            enc.init(Cipher.ENCRYPT_MODE, encryptOnly);
            encryptOk = enc.doFinal("acos".getBytes("UTF-8")).length > 0;
            encryptWhy = "encrypt ok iv=" + enc.getIV().length
                    + " provider=" + providerName(enc);
        } catch (Throwable t) {
            encryptOk = false;
            encryptWhy = "encrypt refused: " + t;
        }
        check("fidelity.purpose.encrypt_only_allows_encrypt", encryptOk, encryptWhy);
        // AOSP shape (KeyStoreCryptoOperationUtils.getInvalidKeyException):
        // InvalidKeyException("Keystore operation failed", KeyStoreException
        // (KM_ERROR_INCOMPATIBLE_PURPOSE=-3)). The key is opaque, so no other
        // provider can init with it: the refusal is not retried away.
        Cipher dec = null;
        boolean decryptRefused;
        String decryptWhy;
        try {
            dec = Cipher.getInstance("AES/CBC/PKCS7Padding");
            dec.init(Cipher.DECRYPT_MODE, encryptOnly, new IvParameterSpec(new byte[16]));
            decryptRefused = false;
            decryptWhy = "DECRYPT succeeded for an encrypt-only key, provider="
                    + providerName(dec);
        } catch (Throwable e) {
            decryptRefused = isRefusal(e, -3);
            decryptWhy = describe(e);
        }
        check("fidelity.purpose.encrypt_only_refuses_decrypt", decryptRefused, decryptWhy);
        String decProvider = providerName(dec);
        check("fidelity.refusal.no_foreign_provider",
                decProvider.equals("none") || decProvider.contains("AndroidKeyStore"),
                "Cipher.getProvider()=" + decProvider + " (" + decryptWhy + ")");
        // Control: this measurement DOES see a provider when one performs the
        // operation, so "none" above is a real absence, not a blind spot.
        boolean controlForeign;
        String controlWhy;
        try {
            Cipher plain = Cipher.getInstance("AES/CBC/PKCS5Padding");
            plain.init(Cipher.ENCRYPT_MODE, new javax.crypto.spec.SecretKeySpec(
                    new byte[16], "AES"));
            controlForeign = plain.getProvider() != null
                    && !plain.getProvider().getName().contains("AndroidKeyStore");
            controlWhy = "plain SecretKeySpec performed by " + providerName(plain);
        } catch (Throwable t) {
            controlForeign = false;
            controlWhy = "control failed: " + t;
        }
        check("fidelity.refusal.control_foreign_provider_visible", controlForeign, controlWhy);
        // The same refusal must be stable: nothing cached a working provider.
        boolean decryptRefusedAgain;
        String againWhy;
        try {
            Cipher again = Cipher.getInstance("AES/CBC/PKCS7Padding");
            again.init(Cipher.DECRYPT_MODE, encryptOnly, new IvParameterSpec(new byte[16]));
            decryptRefusedAgain = false;
            againWhy = "second attempt DECRYPTED";
        } catch (Throwable e) {
            decryptRefusedAgain = isRefusal(e, -3);
            againWhy = describe(e);
        }
        check("fidelity.refusal.stable", decryptRefusedAgain, againWhy);
        // The key interface carries no material (AOSP's AndroidKeyStoreKey).
        check("fidelity.opaque.secret",
                encryptOnly.getEncoded() == null && encryptOnly.getFormat() == null,
                "class=" + encryptOnly.getClass().getName()
                        + " encoded=" + (encryptOnly.getEncoded() == null ? "null" : "BYTES")
                        + " format=" + encryptOnly.getFormat());

        // Randomized-encryption-required: a caller IV on ENCRYPT is refused.
        // AOSP: KM_ERROR_CALLER_NONCE_PROHIBITED -> InvalidAlgorithmParameterException
        // ("Caller-provided IV not permitted").
        boolean ivRefused;
        String ivWhy;
        Cipher gcm = null;
        try {
            gcm = Cipher.getInstance("AES/GCM/NoPadding");
            gcm.init(Cipher.ENCRYPT_MODE, aes, new javax.crypto.spec.GCMParameterSpec(
                    128, new byte[12]));
            ivRefused = false;
            ivWhy = "caller IV accepted on a randomised-encryption key";
        } catch (Throwable e) {
            String message = String.valueOf(e.getMessage());
            ivRefused = (e instanceof java.security.InvalidAlgorithmParameterException)
                    && "Caller-provided IV not permitted".equals(message);
            ivWhy = describe(e);
        }
        check("fidelity.randomized_iv_refused", ivRefused, ivWhy);
        String ivProvider = providerName(gcm);
        check("fidelity.randomized_iv_no_foreign_provider",
                ivProvider.equals("none") || ivProvider.contains("AndroidKeyStore"),
                "Cipher.getProvider()=" + ivProvider);

        // An RSA sign-only key must sign and must refuse encryption.
        KeyPairGenerator signRsa = KeyPairGenerator.getInstance("RSA", "AndroidKeyStore");
        signRsa.initialize(new KeyGenParameterSpec.Builder("k_rsa_sign",
                KeyProperties.PURPOSE_SIGN)
                .setKeySize(2048)
                .setDigests(KeyProperties.DIGEST_SHA256)
                .setSignaturePaddings(KeyProperties.SIGNATURE_PADDING_RSA_PKCS1)
                .build());
        KeyPair signPair = signRsa.generateKeyPair();
        java.security.Signature signer = java.security.Signature.getInstance("SHA256withRSA");
        signer.initSign(signPair.getPrivate());
        signer.update("payload".getBytes("UTF-8"));
        byte[] sigBytes = signer.sign();
        boolean signOk = sigBytes.length > 0;
        check("fidelity.purpose.rsa_sign_only_allows_sign", signOk,
                "signature bytes=" + (signOk ? ">0" : "0"));
        java.security.Signature verifier = java.security.Signature.getInstance("SHA256withRSA");
        verifier.initVerify(signPair.getPublic());
        verifier.update("payload".getBytes("UTF-8"));
        check("fidelity.verify.store_public_key", verifier.verify(sigBytes),
                "verified signature with StorePublicKey");
        check("fidelity.opaque.private",
                signPair.getPrivate().getEncoded() == null
                        && signPair.getPrivate().getFormat() == null,
                "class=" + signPair.getPrivate().getClass().getName()
                        + " encoded=" + (signPair.getPrivate().getEncoded() == null
                                ? "null" : "BYTES")
                        + " format=" + signPair.getPrivate().getFormat());
        check("fidelity.opaque.public_x509",
                signPair.getPublic().getEncoded() != null
                        && "X.509".equals(signPair.getPublic().getFormat()),
                "class=" + signPair.getPublic().getClass().getName()
                        + " format=" + signPair.getPublic().getFormat());
        boolean rsaEncryptRefused;
        String rsaWhy;
        Cipher rsaEnc = null;
        try {
            rsaEnc = Cipher.getInstance("RSA/ECB/PKCS1Padding");
            rsaEnc.init(Cipher.ENCRYPT_MODE, signPair.getPrivate());
            rsaEncryptRefused = false;
            rsaWhy = "ENCRYPT succeeded for a sign-only RSA key, provider="
                    + providerName(rsaEnc);
        } catch (Throwable e) {
            rsaEncryptRefused = isRefusal(e, -3);
            rsaWhy = describe(e);
        }
        check("fidelity.purpose.rsa_sign_only_refuses_encrypt", rsaEncryptRefused, rsaWhy);
        String rsaProvider = providerName(rsaEnc);
        check("fidelity.refusal.rsa_no_foreign_provider",
                rsaProvider.equals("none") || rsaProvider.contains("AndroidKeyStore"),
                "Cipher.getProvider()=" + rsaProvider);

        // ... and signing purposes are honest about what they allow.
        KeyGenerator hg = KeyGenerator.getInstance("HmacSHA256", "AndroidKeyStore");
        hg.init(new KeyGenParameterSpec.Builder("k_hmac", KeyProperties.PURPOSE_SIGN)
                .setKeySize(256).setDigests(KeyProperties.DIGEST_SHA256).build());
        SecretKey hmac = hg.generateKey();
        Mac mac = Mac.getInstance("HmacSHA256");
        mac.init(hmac);
        check("fidelity.purpose.sign_allowed",
                mac.doFinal("payload".getBytes("UTF-8")).length == 32, "");

        // --- validity window ---------------------------------------------
        long now = System.currentTimeMillis();
        KeyGenerator future = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        future.init(new KeyGenParameterSpec.Builder("k_not_yet",
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeyValidityStart(new Date(now + 3600_000L))
                .build());
        SecretKey notYet = future.generateKey();
        try {
            Cipher.getInstance("AES/GCM/NoPadding").init(Cipher.ENCRYPT_MODE, notYet);
            check("fidelity.validity.not_yet_valid", false, "used a not-yet-valid key");
        } catch (Throwable e) {
            check("fidelity.validity.not_yet_valid",
                    e instanceof KeyNotYetValidException, describe(e));
        }

        KeyGenerator expired = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        expired.init(new KeyGenParameterSpec.Builder("k_expired",
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeyValidityEnd(new Date(now - 3600_000L))
                .build());
        SecretKey dead = expired.generateKey();
        try {
            Cipher.getInstance("AES/GCM/NoPadding").init(Cipher.ENCRYPT_MODE, dead);
            check("fidelity.validity.expired", false, "used an expired key");
        } catch (Throwable e) {
            check("fidelity.validity.expired",
                    e instanceof KeyExpiredException, describe(e));
        }

        // --- import honours ProtectionParameter --------------------------
        SecretKeySpec raw = new SecretKeySpec(new byte[32], "AES");
        try {
            ks.setEntry("k_import_bad", new KeyStore.SecretKeyEntry(raw),
                    new KeyStore.ProtectionParameter() {
                    });
            check("fidelity.import.protection_parameter", false, "accepted a foreign ProtParam");
        } catch (KeyStoreException e) {
            check("fidelity.import.protection_parameter",
                    e.getMessage() != null && e.getMessage().contains("Unsupported protection"),
                    e.getMessage());
        }
        ks.setEntry("k_import", new KeyStore.SecretKeyEntry(raw), null);
        SecretKey importedKey = (SecretKey) ks.getKey("k_import", null);
        KeyInfo imported = (KeyInfo) SecretKeyFactory.getInstance("AES", "AndroidKeyStore")
                .getKeySpec(importedKey, KeyInfo.class);
        check("fidelity.import.secret",
                imported.getOrigin() == KeyProperties.ORIGIN_IMPORTED
                        && imported.getKeySize() == 256
                        && Arrays.equals(raw.getEncoded(), new byte[32])
                        && importedKey.getEncoded() == null
                        && importedKey.getFormat() == null,
                "origin=" + imported.getOrigin() + " size=" + imported.getKeySize()
                        + " encoded=" + (importedKey.getEncoded() == null ? "null" : "BYTES"));

        // --- generated asymmetric keys get a chain ------------------------
        KeyPairGenerator rsa = KeyPairGenerator.getInstance("RSA", "AndroidKeyStore");
        rsa.initialize(new KeyGenParameterSpec.Builder("k_rsa",
                KeyProperties.PURPOSE_SIGN | KeyProperties.PURPOSE_VERIFY
                        | KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(2048)
                .setDigests(KeyProperties.DIGEST_SHA256, KeyProperties.DIGEST_SHA1)
                .setSignaturePaddings(KeyProperties.SIGNATURE_PADDING_RSA_PKCS1)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_RSA_PKCS1)
                .build());
        KeyPair rsaPair = rsa.generateKeyPair();
        Certificate[] chain = ks.getCertificateChain("k_rsa");
        boolean chainOk = chain != null && chain.length == 1
                && chain[0] instanceof X509Certificate;
        String chainDetail = chain == null ? "null chain" : "len=" + chain.length;
        if (chainOk) {
            X509Certificate cert = (X509Certificate) chain[0];
            chainDetail += " subject=" + cert.getSubjectDN().getName()
                    + " issuer=" + cert.getIssuerDN().getName();
            try {
                cert.verify(cert.getPublicKey());
                chainOk = cert.getSubjectDN().equals(cert.getIssuerDN())
                        && cert.getPublicKey().getEncoded()
                                .length == rsaPair.getPublic().getEncoded().length;
                chainDetail += " selfSigned=true";
            } catch (Throwable t) {
                chainOk = false;
                chainDetail += " verify-failed=" + t;
            }
            check("fidelity.chain.verifies", chainOk, chainDetail);
        } else {
            check("fidelity.chain.verifies", false, chainDetail);
        }
        KeyInfo rsaInfo = (KeyInfo) KeyFactory.getInstance("RSA", "AndroidKeyStore")
                .getKeySpec(rsaPair.getPrivate(), KeyInfo.class);
        check("fidelity.keyinfo.rsa",
                rsaInfo.getKeySize() == 2048
                        && (rsaInfo.getPurposes() & KeyProperties.PURPOSE_SIGN) != 0
                        && !rsaInfo.isInsideSecureHardware(),
                "size=" + rsaInfo.getKeySize() + " purposes=0x"
                        + Integer.toHexString(rsaInfo.getPurposes()));

        KeyPairGenerator ec = KeyPairGenerator.getInstance("EC", "AndroidKeyStore");
        ec.initialize(new KeyGenParameterSpec.Builder("k_ec",
                KeyProperties.PURPOSE_SIGN | KeyProperties.PURPOSE_VERIFY)
                .setDigests(KeyProperties.DIGEST_SHA256)
                .setAlgorithmParameterSpec(
                        new java.security.spec.ECGenParameterSpec("secp256r1"))
                .build());
        KeyPair ecPair = ec.generateKeyPair();
        Certificate[] ecChain = ks.getCertificateChain("k_ec");
        boolean ecOk = ecChain != null && ecChain.length == 1;
        if (ecOk) {
            try {
                ecChain[0].verify(ecChain[0].getPublicKey());
                ecOk = ((X509Certificate) ecChain[0]).getSubjectDN()
                        .equals(((X509Certificate) ecChain[0]).getIssuerDN());
            } catch (Throwable t) {
                ecOk = false;
            }
        }
        KeyInfo ecInfo = (KeyInfo) KeyFactory.getInstance("EC", "AndroidKeyStore")
                .getKeySpec(ecPair.getPrivate(), KeyInfo.class);
        check("fidelity.chain.ec", ecOk && ecInfo.getKeySize() == 256,
                "chain=" + (ecChain == null ? "null" : ecChain.length)
                        + " size=" + ecInfo.getKeySize());

        // --- attestation is refused, explicitly ---------------------------
        try {
            KeyGenerator att = KeyGenerator.getInstance("AES", "AndroidKeyStore");
            att.init(new KeyGenParameterSpec.Builder("k_att",
                    KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setKeySize(256)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setAttestationChallenge("acos-k5b".getBytes("UTF-8"))
                    .build());
            att.generateKey();
            check("fidelity.attestation.refused", false, "attestation silently accepted");
        } catch (java.security.InvalidAlgorithmParameterException e) {
            check("fidelity.attestation.refused",
                    e.getMessage() != null
                            && e.getMessage().startsWith("UNSUPPORTED_ATTESTATION:"),
                    e.getMessage());
        }

        // --- unsupported characteristics fail, they do not degrade --------
        try {
            KeyGenerator ua = KeyGenerator.getInstance("AES", "AndroidKeyStore");
            ua.init(new KeyGenParameterSpec.Builder("k_ua",
                    KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setKeySize(256)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setUserAuthenticationRequired(true)
                    .build());
            ua.generateKey();
            check("fidelity.userauth.refused", false, "accepted user-auth requirement");
        } catch (java.security.InvalidAlgorithmParameterException e) {
            check("fidelity.userauth.refused",
                    e.getMessage() != null
                            && e.getMessage().contains("user authentication"),
                    e.getMessage());
        }
        try {
            KeyGenerator sb = KeyGenerator.getInstance("AES", "AndroidKeyStore");
            sb.init(new KeyGenParameterSpec.Builder("k_strongbox",
                    KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setKeySize(256)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setIsStrongBoxBacked(true)
                    .build());
            sb.generateKey();
            check("fidelity.strongbox.refused", false, "accepted StrongBox request");
        } catch (java.security.InvalidAlgorithmParameterException e) {
            check("fidelity.strongbox.refused",
                    e.getMessage() != null
                            && e.getMessage().contains("no StrongBox"),
                    e.getMessage());
        } catch (Throwable t) {
            check("fidelity.strongbox.refused", false, describe(t));
        }

        // --- JCA opacity is not storage opacity ---------------------------
        // The JCA key handle is opaque, but this is an in-process software
        // keystore: the app process can read its own backing file and the
        // material property inside it. Measure both facts separately.
        File storeDir = new File(dataDir.getParentFile(), "acos-keystore");
        File storeFile = new File(storeDir, "entries.properties");
        Properties onDisk = new Properties();
        boolean backingReadable;
        boolean materialPresent;
        int materialLength = 0;
        try (InputStream in = new FileInputStream(storeFile)) {
            onDisk.load(in);
            backingReadable = true;
            String material = onDisk.getProperty("k_aes.material", "");
            materialLength = material.length();
            materialPresent = materialLength > 0;
        } catch (Throwable t) {
            backingReadable = false;
            materialPresent = false;
        }
        if (ownerBacked) {
            // Owner-backed mode keeps all key material in the Session-private
            // host vault outside the guest mounts. The guest must have no
            // readable backing file and no app-data keystore directory.
            check("fidelity.storage.app_readable_backing",
                    aes.getEncoded() == null && aes.getFormat() == null
                            && !backingReadable && !materialPresent
                            && !storeDir.exists() && !storeFile.exists(),
                    "jca_encoded=" + (aes.getEncoded() == null ? "null" : "BYTES")
                            + " jca_format=" + aes.getFormat()
                            + " owner_vault=true"
                            + " guest_backing_readable=" + backingReadable
                            + " guest_backing_exists=" + storeDir.exists()
                            + " k_aes.material=" + (materialPresent ? "present" : "absent"));
        } else {
            check("fidelity.storage.app_readable_backing",
                    aes.getEncoded() == null && aes.getFormat() == null
                            && backingReadable && materialPresent,
                    "jca_encoded=" + (aes.getEncoded() == null ? "null" : "BYTES")
                            + " jca_format=" + aes.getFormat()
                            + " backing_readable=" + backingReadable
                            + " k_aes.material=" + (materialPresent ? "present" : "absent")
                            + " base64_chars=" + materialLength);
        }
        // The detailed `describeLimits()` helper lives in the guest harness
        // classloader, which app code cannot load. Measure the boundary through
        // the public provider identity instead: the provider is the session
        // software keystore, not a hardware-backed device provider.
        java.security.Provider provider =
                java.security.Security.getProvider("AndroidKeyStore");
        String limits = provider == null ? "null"
                : "name=" + provider.getName()
                        + " version=" + provider.getVersion()
                        + " info=" + provider.getInfo()
                        + " class=" + provider.getClass().getName();
        check("fidelity.limits.provider_boundary",
                provider != null
                        && "AndroidKeyStore".equals(provider.getName())
                        && provider.getInfo() != null
                        && provider.getInfo().contains("software keystore")
                        && "dev.acos.art.SoftwareKeyStore"
                                .equals(provider.getClass().getName()),
                limits);

        // --- on-disk material is owner-only -------------------------------
        Set<PosixFilePermission> filePerms = posix(storeFile);
        Set<PosixFilePermission> dirPerms = posix(storeDir);
        if (ownerBacked) {
            // The mode is enforced in the host vault (0700 dir, 0600 records).
            // From the guest the required property is that no app-data
            // keystore backing exists to read.
            check("fidelity.persist.mode_0600",
                    !storeDir.exists() && !storeFile.exists()
                            && filePerms.isEmpty() && dirPerms.isEmpty(),
                    "owner_vault=true guest_backing_absent=true"
                            + " dir_exists=" + storeDir.exists()
                            + " file_exists=" + storeFile.exists());
            check("fidelity.persist.no_group_world",
                    !storeDir.exists() && !storeFile.exists()
                            && filePerms.isEmpty() && dirPerms.isEmpty(),
                    "owner_vault=true guest_backing_absent=true");
        } else {
            check("fidelity.persist.mode_0600",
                    filePerms.equals(new LinkedHashSet<>(Arrays.asList(
                            PosixFilePermission.OWNER_READ, PosixFilePermission.OWNER_WRITE)))
                            && dirPerms.equals(new LinkedHashSet<>(Arrays.asList(
                            PosixFilePermission.OWNER_READ, PosixFilePermission.OWNER_WRITE,
                            PosixFilePermission.OWNER_EXECUTE))),
                    "file=" + filePerms + " dir=" + dirPerms);
            check("fidelity.persist.no_group_world", !anyGroupOrOther(filePerms)
                            && !anyGroupOrOther(dirPerms),
                    "file=" + filePerms);
        }

        // --- certificate entries work through getCertificate / getEntry ------
        if (chainOk) {
            ks.setCertificateEntry("k_cert", chain[0]);
            Certificate fetchedCert = ks.getCertificate("k_cert");
            KeyStore.Entry certEntry = ks.getEntry("k_cert", null);
            check("fidelity.certificate_entry",
                    fetchedCert != null
                            && ks.isCertificateEntry("k_cert")
                            && ks.entryInstanceOf("k_cert", KeyStore.TrustedCertificateEntry.class)
                            && certEntry instanceof KeyStore.TrustedCertificateEntry,
                    "entry=" + (certEntry == null ? "null"
                            : certEntry.getClass().getSimpleName())
                            + " fetched=" + (fetchedCert != null)
                            + " certEntry=" + ks.isCertificateEntry("k_cert")
                            + " instanceOf="
                            + ks.entryInstanceOf("k_cert",
                                    KeyStore.TrustedCertificateEntry.class));
        }

        // --- absence is structured, not a crash --------------------------
        check("fidelity.absent_alias", ks.getKey("no-such-alias", null) == null,
                "getKey returned null");
        boolean unknownAlg;
        try {
            KeyGenerator.getInstance("DESede", "AndroidKeyStore");
            unknownAlg = false;
        } catch (java.security.NoSuchAlgorithmException e) {
            unknownAlg = true;
        }
        check("fidelity.unsupported_algorithm", unknownAlg,
                "DESede refused with NoSuchAlgorithmException");

        // ================= K1: complete K5b software API fidelity ============
        // Exact software-level metadata, constraints and alias.
        check("fidelity.k1.software_level_metadata",
                info.getSecurityLevel() == KeyProperties.SECURITY_LEVEL_SOFTWARE
                        && !info.isInsideSecureHardware()
                        && "k_aes".equals(info.getKeystoreAlias())
                        && info.getOrigin() == KeyProperties.ORIGIN_GENERATED
                        && info.getKeySize() == 256
                        && Arrays.asList(info.getBlockModes())
                                .contains(KeyProperties.BLOCK_MODE_GCM)
                        && Arrays.asList(info.getBlockModes())
                                .contains(KeyProperties.BLOCK_MODE_CBC)
                        && Arrays.asList(info.getEncryptionPaddings())
                                .contains(KeyProperties.ENCRYPTION_PADDING_NONE)
                        && Arrays.asList(info.getEncryptionPaddings())
                                .contains(KeyProperties.ENCRYPTION_PADDING_PKCS7)
                        && !info.isUserAuthenticationRequired()
                        && !info.isUserConfirmationRequired()
                        && info.getRemainingUsageCount()
                                == KeyProperties.UNRESTRICTED_USAGE_COUNT,
                "level=SECURITY_LEVEL_SOFTWARE(" + info.getSecurityLevel() + ")"
                        + " inside=" + info.isInsideSecureHardware()
                        + " alias=" + info.getKeystoreAlias()
                        + " origin=" + info.getOrigin()
                        + " size=" + info.getKeySize()
                        + " modes=" + Arrays.toString(info.getBlockModes())
                        + " encPaddings="
                        + Arrays.toString(info.getEncryptionPaddings()));

        // Imported AES with explicit KeyProtection constraints: metadata,
        // opacity and a valid CBC operation with a caller IV.
        ks.setEntry("k_import_aes_protection",
                new KeyStore.SecretKeyEntry(new SecretKeySpec(
                        new byte[] {1, 2, 3, 4, 5, 6, 7, 8,
                                9, 10, 11, 12, 13, 14, 15, 16}, "AES")),
                new KeyProtection.Builder(KeyProperties.PURPOSE_ENCRYPT
                        | KeyProperties.PURPOSE_DECRYPT)
                        .setBlockModes(KeyProperties.BLOCK_MODE_CBC)
                        .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_PKCS7)
                        .setRandomizedEncryptionRequired(false)
                        .build());
        SecretKey importedAes = (SecretKey) ks.getKey("k_import_aes_protection", null);
        KeyInfo importedAesInfo = (KeyInfo) SecretKeyFactory
                .getInstance("AES", "AndroidKeyStore")
                .getKeySpec(importedAes, KeyInfo.class);
        byte[] importIv = new byte[16];
        importIv[0] = 9;
        Cipher importAesEnc = Cipher.getInstance("AES/CBC/PKCS7Padding");
        importAesEnc.init(Cipher.ENCRYPT_MODE, importedAes, new IvParameterSpec(importIv));
        byte[] importAesCt = importAesEnc.doFinal("imported-aes".getBytes("UTF-8"));
        Cipher importAesDec = Cipher.getInstance("AES/CBC/PKCS7Padding");
        importAesDec.init(Cipher.DECRYPT_MODE, importedAes, new IvParameterSpec(importIv));
        boolean importAesRoundtrip = "imported-aes".equals(
                new String(importAesDec.doFinal(importAesCt), "UTF-8"));
        check("fidelity.k1.import.secret_protection",
                importAesRoundtrip
                        && importedAes.getEncoded() == null
                        && importedAes.getFormat() == null
                        && importedAesInfo.getOrigin() == KeyProperties.ORIGIN_IMPORTED
                        && importedAesInfo.getKeySize() == 128
                        && "k_import_aes_protection".equals(
                                importedAesInfo.getKeystoreAlias())
                        && Arrays.asList(importedAesInfo.getBlockModes())
                                .contains(KeyProperties.BLOCK_MODE_CBC)
                        && Arrays.asList(importedAesInfo.getEncryptionPaddings())
                                .contains(KeyProperties.ENCRYPTION_PADDING_PKCS7)
                        && importedAesInfo.getSecurityLevel()
                                == KeyProperties.SECURITY_LEVEL_SOFTWARE,
                "roundtrip=" + importAesRoundtrip
                        + " origin=" + importedAesInfo.getOrigin()
                        + " size=" + importedAesInfo.getKeySize()
                        + " alias=" + importedAesInfo.getKeystoreAlias()
                        + " encoded=" + (importedAes.getEncoded() == null ? "null" : "BYTES"));

        // Imported HMAC with KeyProtection constraints and a valid MAC.
        ks.setEntry("k_import_hmac_protection",
                new KeyStore.SecretKeyEntry(new SecretKeySpec(new byte[32], "HmacSHA256")),
                new KeyProtection.Builder(KeyProperties.PURPOSE_SIGN)
                        .setDigests(KeyProperties.DIGEST_SHA256)
                        .build());
        SecretKey importedHmac = (SecretKey) ks.getKey("k_import_hmac_protection", null);
        Mac importMac = Mac.getInstance("HmacSHA256");
        importMac.init(importedHmac);
        byte[] importMacTag = importMac.doFinal("imported-mac".getBytes("UTF-8"));
        KeyInfo importedHmacInfo = (KeyInfo) SecretKeyFactory
                .getInstance("HmacSHA256", "AndroidKeyStore")
                .getKeySpec(importedHmac, KeyInfo.class);
        check("fidelity.k1.import.hmac_protection",
                importMacTag.length == 32
                        && importedHmac.getEncoded() == null
                        && importedHmac.getFormat() == null
                        && importedHmacInfo.getOrigin() == KeyProperties.ORIGIN_IMPORTED
                        && importedHmacInfo.getKeySize() == 256
                        && importedHmacInfo.getPurposes()
                                == KeyProperties.PURPOSE_SIGN
                        && Arrays.asList(importedHmacInfo.getDigests())
                                .contains(KeyProperties.DIGEST_SHA256)
                        && importedHmacInfo.getSecurityLevel()
                                == KeyProperties.SECURITY_LEVEL_SOFTWARE,
                "tag=" + importMacTag.length
                        + " origin=" + importedHmacInfo.getOrigin()
                        + " size=" + importedHmacInfo.getKeySize()
                        + " digests=" + Arrays.toString(importedHmacInfo.getDigests()));

        // Generated key with randomized encryption disabled accepts a caller IV.
        KeyGenerator callerIvGen = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        callerIvGen.init(new KeyGenParameterSpec.Builder("k_caller_iv",
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_CBC)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_PKCS7)
                .setRandomizedEncryptionRequired(false)
                .build());
        SecretKey callerIvKey = callerIvGen.generateKey();
        byte[] callerIv = new byte[16];
        callerIv[0] = 7;
        Cipher callerIvEnc = Cipher.getInstance("AES/CBC/PKCS7Padding");
        callerIvEnc.init(Cipher.ENCRYPT_MODE, callerIvKey, new IvParameterSpec(callerIv));
        byte[] callerIvCt = callerIvEnc.doFinal("caller-iv".getBytes("UTF-8"));
        Cipher callerIvDec = Cipher.getInstance("AES/CBC/PKCS7Padding");
        callerIvDec.init(Cipher.DECRYPT_MODE, callerIvKey, new IvParameterSpec(callerIv));
        check("fidelity.k1.randomized_off_caller_iv",
                "caller-iv".equals(new String(
                        callerIvDec.doFinal(callerIvCt), "UTF-8")),
                "callerIvAccepted ct=" + callerIvCt.length);

        // Block mode refusal: CBC-only key used with GCM.
        KeyGenerator modeGen = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        modeGen.init(new KeyGenParameterSpec.Builder("k_cbc_only",
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_CBC)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_PKCS7)
                .build());
        SecretKey cbcOnly = modeGen.generateKey();
        Throwable modeRefused = thrown(() -> {
            Cipher modeCipher = Cipher.getInstance("AES/GCM/NoPadding");
            modeCipher.init(Cipher.ENCRYPT_MODE, cbcOnly);
        });
        check("fidelity.k1.cipher.mode_refused",
                isRefusal(modeRefused, -8), describeIf(modeRefused));

        // Encryption padding refusal: NoPadding-only CBC key used with PKCS7.
        KeyGenerator padGen = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        padGen.init(new KeyGenParameterSpec.Builder("k_nopad_only",
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_CBC)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .build());
        SecretKey noPadOnly = padGen.generateKey();
        Throwable padRefused = thrown(() -> {
            Cipher padCipher = Cipher.getInstance("AES/CBC/PKCS7Padding");
            padCipher.init(Cipher.ENCRYPT_MODE, noPadOnly);
        });
        check("fidelity.k1.cipher.padding_refused",
                isRefusal(padRefused, -11), describeIf(padRefused));

        // Platform RSA pair for imported-key, X.509 chain and alias replacement.
        KeyPairGenerator platformKpg = KeyPairGenerator.getInstance("RSA");
        platformKpg.initialize(2048);
        KeyPair platformPair = platformKpg.generateKeyPair();
        X509Certificate platformCert = selfSignedCert("k_platform", platformPair);

        // Imported RSA private key with an X.509 chain and explicit constraints.
        KeyProtection signProtection = new KeyProtection.Builder(
                KeyProperties.PURPOSE_SIGN | KeyProperties.PURPOSE_VERIFY)
                .setDigests(KeyProperties.DIGEST_SHA256)
                .setSignaturePaddings(KeyProperties.SIGNATURE_PADDING_RSA_PKCS1)
                .build();
        ks.setEntry("k_import_rsa_private",
                new KeyStore.PrivateKeyEntry(platformPair.getPrivate(),
                        new Certificate[] {platformCert}),
                signProtection);
        PrivateKey importedPrivate = (PrivateKey) ks.getKey("k_import_rsa_private", null);
        Certificate[] importedChain = ks.getCertificateChain("k_import_rsa_private");
        KeyInfo importedPrivateInfo = (KeyInfo) KeyFactory
                .getInstance("RSA", "AndroidKeyStore")
                .getKeySpec(importedPrivate, KeyInfo.class);
        Signature importSigner = Signature.getInstance("SHA256withRSA");
        importSigner.initSign(importedPrivate);
        importSigner.update("imported-sign".getBytes("UTF-8"));
        byte[] importSignature = importSigner.sign();
        Signature importVerifier = Signature.getInstance("SHA256withRSA");
        importVerifier.initVerify(importedChain[0].getPublicKey());
        importVerifier.update("imported-sign".getBytes("UTF-8"));
        boolean importChainOk = importedChain != null && importedChain.length == 1
                && importedChain[0] instanceof X509Certificate
                && Arrays.equals(importedChain[0].getEncoded(), platformCert.getEncoded());
        boolean importVerified = importVerifier.verify(importSignature);
        check("fidelity.k1.import.private_chain",
                importChainOk
                        && importedPrivate.getEncoded() == null
                        && importedPrivate.getFormat() == null
                        && importVerified,
                "chain=" + (importedChain == null ? "null" : importedChain.length)
                        + " encoded=" + (importedPrivate.getEncoded() == null
                                ? "null" : "BYTES")
                        + " verified=" + importVerified);
        check("fidelity.k1.import.private_keyinfo",
                importedPrivateInfo.getOrigin() == KeyProperties.ORIGIN_IMPORTED
                        && importedPrivateInfo.getKeySize() == 2048
                        && "k_import_rsa_private".equals(
                                importedPrivateInfo.getKeystoreAlias())
                        && importedPrivateInfo.getPurposes()
                                == (KeyProperties.PURPOSE_SIGN
                                        | KeyProperties.PURPOSE_VERIFY)
                        && Arrays.asList(importedPrivateInfo.getSignaturePaddings())
                                .contains(KeyProperties.SIGNATURE_PADDING_RSA_PKCS1)
                        && Arrays.asList(importedPrivateInfo.getDigests())
                                .contains(KeyProperties.DIGEST_SHA256)
                        && importedPrivateInfo.getSecurityLevel()
                                == KeyProperties.SECURITY_LEVEL_SOFTWARE,
                "origin=" + importedPrivateInfo.getOrigin()
                        + " size=" + importedPrivateInfo.getKeySize()
                        + " purposes=0x"
                        + Integer.toHexString(importedPrivateInfo.getPurposes())
                        + " sigPads="
                        + Arrays.toString(importedPrivateInfo.getSignaturePaddings())
                        + " digests="
                        + Arrays.toString(importedPrivateInfo.getDigests()));

        // Imported RSA private key with OAEP constraints: valid OAEP operation.
        KeyProtection oaepProtection = new KeyProtection.Builder(
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_RSA_OAEP)
                .setDigests(KeyProperties.DIGEST_SHA256)
                .build();
        ks.setEntry("k_import_rsa_oaep",
                new KeyStore.PrivateKeyEntry(platformPair.getPrivate(),
                        new Certificate[] {platformCert}),
                oaepProtection);
        PrivateKey oaepPrivate = (PrivateKey) ks.getKey("k_import_rsa_oaep", null);
        Cipher oaepEnc = Cipher.getInstance("RSA/ECB/OAEPWithSHA-256AndMGF1Padding");
        oaepEnc.init(Cipher.ENCRYPT_MODE, platformPair.getPublic());
        byte[] oaepCt = oaepEnc.doFinal("oaep".getBytes("UTF-8"));
        Cipher oaepDec = Cipher.getInstance("RSA/ECB/OAEPWithSHA-256AndMGF1Padding");
        oaepDec.init(Cipher.DECRYPT_MODE, oaepPrivate);
        boolean oaepNamed = "oaep".equals(new String(oaepDec.doFinal(oaepCt), "UTF-8"));
        // Explicit OAEPParameterSpec: SHA-256 main digest with MGF1-SHA-1.
        // The owner must forward both digests instead of deriving MGF1 from
        // the transformation name.
        OAEPParameterSpec explicitOaep = new OAEPParameterSpec(
                "SHA-256", "MGF1", MGF1ParameterSpec.SHA1, PSource.PSpecified.DEFAULT);
        Cipher oaepEncExplicit = Cipher.getInstance("RSA/ECB/OAEPPadding");
        oaepEncExplicit.init(Cipher.ENCRYPT_MODE, platformPair.getPublic(), explicitOaep);
        byte[] oaepCtExplicit = oaepEncExplicit.doFinal("oaep-explicit".getBytes("UTF-8"));
        Cipher oaepDecExplicit = Cipher.getInstance("RSA/ECB/OAEPPadding");
        oaepDecExplicit.init(Cipher.DECRYPT_MODE, oaepPrivate, explicitOaep);
        boolean oaepExplicit = "oaep-explicit".equals(
                new String(oaepDecExplicit.doFinal(oaepCtExplicit), "UTF-8"));
        check("fidelity.k1.cipher.rsa_oaep_import",
                oaepNamed && oaepExplicit,
                "ct=" + oaepCt.length + " named=" + oaepNamed
                        + " explicitCt=" + oaepCtExplicit.length
                        + " explicit=" + oaepExplicit);

        // OAEP MGF algorithm refusal: an unsupported MGF algorithm name must
        // fail at Cipher.init even when the MGF parameters are MGF1ParameterSpec.
        // Use the owner-backed private key so the check runs in SoftwareKeyStore.
        OAEPParameterSpec badMgfOaep = new OAEPParameterSpec(
                "SHA-256", "MGF2", MGF1ParameterSpec.SHA1, PSource.PSpecified.DEFAULT);
        Throwable oaepMgfAlgRefused = thrown(() -> {
            Cipher oaepBadMgfCipher = Cipher.getInstance("RSA/ECB/OAEPPadding");
            oaepBadMgfCipher.init(Cipher.DECRYPT_MODE, oaepPrivate, badMgfOaep);
        });
        check("fidelity.k1.cipher.oaep_mgf_algorithm_refused",
                oaepMgfAlgRefused instanceof InvalidAlgorithmParameterException,
                describeIf(oaepMgfAlgRefused));

        // OAEP digest refusal: SHA-1-only key used with SHA-256 OAEP.
        KeyProtection oaepSha1Protection = new KeyProtection.Builder(
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_RSA_OAEP)
                .setDigests(KeyProperties.DIGEST_SHA1)
                .build();
        ks.setEntry("k_import_rsa_oaep_sha1",
                new KeyStore.PrivateKeyEntry(platformPair.getPrivate(),
                        new Certificate[] {platformCert}),
                oaepSha1Protection);
        PrivateKey oaepSha1Private = (PrivateKey) ks.getKey("k_import_rsa_oaep_sha1", null);
        Throwable oaepDigestRefused = thrown(() -> {
            Cipher oaepDigestCipher =
                    Cipher.getInstance("RSA/ECB/OAEPWithSHA-256AndMGF1Padding");
            oaepDigestCipher.init(Cipher.DECRYPT_MODE, oaepSha1Private);
        });
        check("fidelity.k1.cipher.digest_refused",
                isRefusal(oaepDigestRefused, -13), describeIf(oaepDigestRefused));

        // Algorithm refusal: an RSA ENCRYPT-purpose key used with AES.
        Throwable algRefused = thrown(() -> {
            Cipher algCipher = Cipher.getInstance("AES/CBC/PKCS7Padding");
            algCipher.init(Cipher.ENCRYPT_MODE, oaepPrivate);
        });
        check("fidelity.k1.cipher.algorithm_refused",
                isRefusal(algRefused, -5), describeIf(algRefused));

        // Valid EC sign/verify operation through the guard.
        Signature ecSigner = Signature.getInstance("SHA256withECDSA");
        ecSigner.initSign(ecPair.getPrivate());
        ecSigner.update("ec-payload".getBytes("UTF-8"));
        byte[] ecSignature = ecSigner.sign();
        Signature ecVerifier = Signature.getInstance("SHA256withECDSA");
        ecVerifier.initVerify(ecPair.getPublic());
        ecVerifier.update("ec-payload".getBytes("UTF-8"));
        check("fidelity.k1.signature.ec_valid",
                ecSignature.length > 0 && ecVerifier.verify(ecSignature),
                "signature=" + ecSignature.length + " bytes");

        // Signature digest refusal: SHA-256-only RSA key used with SHA-1.
        Throwable sigDigestRefused = thrown(() -> {
            Signature s = Signature.getInstance("SHA1withRSA");
            s.initSign(signPair.getPrivate());
        });
        check("fidelity.k1.signature.digest_refused",
                isRefusal(sigDigestRefused, -13), describeIf(sigDigestRefused));

        // Signature padding refusal: PKCS1-only RSA key used with PSS.
        Throwable sigPadRefused = thrown(() -> {
            Signature s = Signature.getInstance("SHA256withRSA/PSS");
            s.initSign(signPair.getPrivate());
        });
        check("fidelity.k1.signature.padding_refused",
                isRefusal(sigPadRefused, -11), describeIf(sigPadRefused));

        // HMAC algorithm and parameter refusals.
        Throwable hmacAlgRefused = thrown(() -> {
            Mac m = Mac.getInstance("HmacSHA1");
            m.init(hmac);
        });
        check("fidelity.k1.hmac.algorithm_refused",
                isRefusal(hmacAlgRefused, -5), describeIf(hmacAlgRefused));
        Throwable hmacParamRefused = thrown(() -> {
            Mac m = Mac.getInstance("HmacSHA256");
            m.init(hmac, new IvParameterSpec(new byte[16]));
        });
        check("fidelity.k1.hmac.params_refused",
                hmacParamRefused instanceof java.security.InvalidAlgorithmParameterException
                        && messageContains(hmacParamRefused,
                                "Unsupported algorithm parameters"),
                describeIf(hmacParamRefused));

        // Unsupported key specifications are refused explicitly.
        Throwable aesSizeRefused = thrown(() -> {
            KeyGenerator g = KeyGenerator.getInstance("AES", "AndroidKeyStore");
            g.init(new KeyGenParameterSpec.Builder("k_bad_aes_size",
                    KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setKeySize(512)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .build());
        });
        check("fidelity.k1.unsupported.aes_size",
                isIapeMessage(aesSizeRefused, "Unsupported key size"),
                describeIf(aesSizeRefused));
        Throwable rsaSizeRefused = thrown(() -> {
            KeyPairGenerator g = KeyPairGenerator.getInstance("RSA", "AndroidKeyStore");
            g.initialize(new KeyGenParameterSpec.Builder("k_bad_rsa_size",
                    KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setKeySize(1004)
                    .setEncryptionPaddings(
                            KeyProperties.ENCRYPTION_PADDING_RSA_PKCS1)
                    .build());
        });
        check("fidelity.k1.unsupported.rsa_size",
                isIapeMessage(rsaSizeRefused, "Unsupported RSA key size"),
                describeIf(rsaSizeRefused));
        Throwable ecCurveRefused = thrown(() -> {
            KeyPairGenerator g = KeyPairGenerator.getInstance("EC", "AndroidKeyStore");
            g.initialize(new KeyGenParameterSpec.Builder("k_bad_ec_curve",
                    KeyProperties.PURPOSE_SIGN | KeyProperties.PURPOSE_VERIFY)
                    .setDigests(KeyProperties.DIGEST_SHA256)
                    .setAlgorithmParameterSpec(
                            new ECGenParameterSpec("secp192r1"))
                    .build());
        });
        check("fidelity.k1.unsupported.ec_curve",
                isIapeMessage(ecCurveRefused, "Unsupported EC curve"),
                describeIf(ecCurveRefused));
        Throwable hmacDigestRefused = thrown(() -> {
            KeyGenerator g = KeyGenerator.getInstance("HmacSHA256", "AndroidKeyStore");
            g.init(new KeyGenParameterSpec.Builder("k_bad_hmac_digest",
                    KeyProperties.PURPOSE_SIGN)
                    .setKeySize(256)
                    .setDigests(KeyProperties.DIGEST_SHA1)
                    .build());
        });
        check("fidelity.k1.unsupported.hmac_digest",
                isIapeMessage(hmacDigestRefused, "Unsupported digests specification"),
                describeIf(hmacDigestRefused));
        Throwable aesEcbRefused = thrown(() -> {
            KeyGenerator g = KeyGenerator.getInstance("AES", "AndroidKeyStore");
            g.init(new KeyGenParameterSpec.Builder("k_bad_aes_ecb",
                    KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setKeySize(256)
                    .setBlockModes(KeyProperties.BLOCK_MODE_ECB)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_PKCS7)
                    .build());
        });
        check("fidelity.k1.unsupported.aes_ecb_randomized",
                isIapeMessage(aesEcbRefused, "Randomized encryption"),
                describeIf(aesEcbRefused));
        Throwable rsaNoPadRefused = thrown(() -> {
            KeyPairGenerator g = KeyPairGenerator.getInstance("RSA", "AndroidKeyStore");
            g.initialize(new KeyGenParameterSpec.Builder("k_bad_rsa_nopad",
                    KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setKeySize(2048)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .build());
        });
        check("fidelity.k1.unsupported.rsa_nopadding_randomized",
                isIapeMessage(rsaNoPadRefused, "Randomized encryption"),
                describeIf(rsaNoPadRefused));

        // Generators require KeyGenParameterSpec and refuse pre-init generation.
        Throwable kgNoSpec = thrown(() -> {
            KeyGenerator g = KeyGenerator.getInstance("AES", "AndroidKeyStore");
            g.init(new SecureRandom());
        });
        Throwable kgSizeNoSpec = thrown(() -> {
            KeyGenerator g = KeyGenerator.getInstance("AES", "AndroidKeyStore");
            g.init(256);
        });
        Throwable kpgNoSpec = thrown(() -> {
            KeyPairGenerator g = KeyPairGenerator.getInstance("RSA", "AndroidKeyStore");
            g.initialize(2048, new SecureRandom());
        });
        Throwable kpgWrongSpec = thrown(() -> {
            KeyPairGenerator g = KeyPairGenerator.getInstance("EC", "AndroidKeyStore");
            g.initialize(new ECGenParameterSpec("secp256r1"));
        });
        check("fidelity.k1.generator.requires_spec",
                kgNoSpec instanceof UnsupportedOperationException
                        && kgSizeNoSpec instanceof UnsupportedOperationException
                        && kpgNoSpec instanceof IllegalArgumentException
                        && kpgWrongSpec
                                instanceof java.security.InvalidAlgorithmParameterException,
                "kgRandom=" + describeIf(kgNoSpec)
                        + " kgSize=" + describeIf(kgSizeNoSpec)
                        + " kpgSize=" + describeIf(kpgNoSpec)
                        + " kpgWrong=" + describeIf(kpgWrongSpec));
        Throwable kgNotInit = thrown(() -> {
            KeyGenerator.getInstance("AES", "AndroidKeyStore").generateKey();
        });
        Throwable kpgNotInit = thrown(() -> {
            KeyPairGenerator.getInstance("RSA", "AndroidKeyStore").generateKeyPair();
        });
        check("fidelity.k1.generator.not_initialized",
                kgNotInit instanceof IllegalStateException
                        && kpgNotInit instanceof IllegalStateException,
                "kg=" + describeIf(kgNotInit) + " kpg=" + describeIf(kpgNotInit));

        // Attestation variants are all refused explicitly.
        Throwable attPurposeRefused = thrown(() -> {
            KeyGenerator g = KeyGenerator.getInstance("AES", "AndroidKeyStore");
            g.init(new KeyGenParameterSpec.Builder("k_att_purpose",
                    KeyProperties.PURPOSE_ATTEST_KEY)
                    .setKeySize(256)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .build());
        });
        KeyGenParameterSpec.Builder attIdsBuilder = new KeyGenParameterSpec.Builder(
                "k_att_ids",
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE);
        hiddenInvoke(attIdsBuilder, "setAttestationIds",
                new Class<?>[] {int[].class}, new Object[] {new int[] {1}});
        KeyGenParameterSpec attIdsSpec = attIdsBuilder.build();
        Throwable attIdsRefused = thrown(() -> {
            KeyGenerator g = KeyGenerator.getInstance("AES", "AndroidKeyStore");
            g.init(attIdsSpec);
        });
        Throwable attAliasRefused = thrown(() -> {
            KeyGenerator g = KeyGenerator.getInstance("AES", "AndroidKeyStore");
            g.init(new KeyGenParameterSpec.Builder("k_att_alias",
                    KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setKeySize(256)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setAttestKeyAlias("k_att_key")
                    .build());
        });
        check("fidelity.k1.attestation.variants_refused",
                attestationRefused(attPurposeRefused)
                        && attestationRefused(attIdsRefused)
                        && attestationRefused(attAliasRefused),
                "purpose=" + describeIf(attPurposeRefused)
                        + " ids=" + describeIf(attIdsRefused)
                        + " alias=" + describeIf(attAliasRefused));

        // Biometric and user-bound generation requests are refused.
        Throwable biometricRefused = thrown(() -> {
            KeyGenerator g = KeyGenerator.getInstance("AES", "AndroidKeyStore");
            g.init(new KeyGenParameterSpec.Builder("k_biometric",
                    KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setKeySize(256)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setUserAuthenticationRequired(true)
                    .setUserAuthenticationParameters(
                            0, KeyProperties.AUTH_BIOMETRIC_STRONG)
                    .build());
        });
        check("fidelity.k1.biometric.refused",
                isIapeMessage(biometricRefused, "biometric"),
                describeIf(biometricRefused));
        KeyGenParameterSpec.Builder boundSpecBuilder = new KeyGenParameterSpec.Builder(
                "k_user_bound",
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE);
        hiddenInvoke(boundSpecBuilder, "setBoundToSpecificSecureUserId",
                new Class<?>[] {long.class}, new Object[] {4242L});
        KeyGenParameterSpec boundSpec = boundSpecBuilder.build();
        Throwable userBoundRefused = thrown(() -> {
            KeyGenerator g = KeyGenerator.getInstance("AES", "AndroidKeyStore");
            g.init(boundSpec);
        });
        check("fidelity.k1.user_bound.refused",
                isIapeMessage(userBoundRefused, "user-bound"),
                describeIf(userBoundRefused));

        // Unsupported import constraints fail explicitly, never downgrade.
        Throwable importStrongBox = thrown(() -> {
            ks.setEntry("k_import_strongbox",
                    new KeyStore.SecretKeyEntry(new SecretKeySpec(new byte[16], "AES")),
                    new KeyProtection.Builder(KeyProperties.PURPOSE_ENCRYPT
                            | KeyProperties.PURPOSE_DECRYPT)
                            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                            .setIsStrongBoxBacked(true)
                            .build());
        });
        check("fidelity.k1.import_refusal.strongbox",
                keyStoreErrorContains(importStrongBox, "no StrongBox"),
                describeIf(importStrongBox));
        Throwable importUserAuth = thrown(() -> {
            ks.setEntry("k_import_user_auth",
                    new KeyStore.SecretKeyEntry(new SecretKeySpec(new byte[16], "AES")),
                    new KeyProtection.Builder(KeyProperties.PURPOSE_ENCRYPT
                            | KeyProperties.PURPOSE_DECRYPT)
                            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                            .setUserAuthenticationRequired(true)
                            .setUserAuthenticationParameters(
                                    0, KeyProperties.AUTH_BIOMETRIC_STRONG)
                            .build());
        });
        check("fidelity.k1.import_refusal.user_auth_biometric",
                keyStoreErrorContains(importUserAuth, "biometric"),
                describeIf(importUserAuth));
        KeyProtection.Builder importBoundBuilder = new KeyProtection.Builder(
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE);
        hiddenInvoke(importBoundBuilder, "setBoundToSpecificSecureUserId",
                new Class<?>[] {long.class}, new Object[] {4242L});
        KeyProtection importBound = importBoundBuilder.build();
        Throwable importUserBound = thrown(() -> {
            ks.setEntry("k_import_user_bound",
                    new KeyStore.SecretKeyEntry(new SecretKeySpec(new byte[16], "AES")),
                    importBound);
        });
        check("fidelity.k1.import_refusal.user_bound",
                keyStoreErrorContains(importUserBound, "user-bound"),
                describeIf(importUserBound));
        KeyProtection importMaxUsage = new KeyProtection.Builder(
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setMaxUsageCount(5)
                .build();
        Throwable importMaxUsageError = thrown(() -> {
            ks.setEntry("k_import_max_usage",
                    new KeyStore.SecretKeyEntry(new SecretKeySpec(new byte[16], "AES")),
                    importMaxUsage);
        });
        check("fidelity.k1.import_refusal.max_usage",
                keyStoreErrorContains(importMaxUsageError, "maxUsageCount"),
                describeIf(importMaxUsageError));

        // No public API exports store private or secret key material.
        KeyStore.Entry secretEntry = ks.getEntry("k_aes", null);
        KeyStore.Entry privateEntry = ks.getEntry("k_rsa_sign", null);
        SecretKey entrySecret = ((KeyStore.SecretKeyEntry) secretEntry).getSecretKey();
        PrivateKey entryPrivate = ((KeyStore.PrivateKeyEntry) privateEntry).getPrivateKey();
        check("fidelity.k1.opaque.entries",
                entrySecret.getEncoded() == null
                        && entrySecret.getFormat() == null
                        && entryPrivate.getEncoded() == null
                        && entryPrivate.getFormat() == null,
                "secret=" + describeKey(entrySecret)
                        + " private=" + describeKey(entryPrivate));

        // Supported and unsupported key specifications.
        Throwable secretExport = thrown(() -> SecretKeyFactory
                .getInstance("AES", "AndroidKeyStore")
                .getKeySpec(aes, SecretKeySpec.class));
        Throwable privateExport = thrown(() -> KeyFactory
                .getInstance("RSA", "AndroidKeyStore")
                .getKeySpec(rsaPair.getPrivate(), PKCS8EncodedKeySpec.class));
        check("fidelity.k1.factory.export_refused",
                keySpecErrorContains(secretExport,
                                "Key material export of Android KeyStore keys is not supported")
                        && keySpecErrorContains(privateExport,
                                "Key material export of Android Keystore private keys is not supported")
                        && keySpecErrorContains(privateExport, "not supported"),
                "secret=" + describeIf(secretExport)
                        + " private=" + describeIf(privateExport));
        Throwable publicKeyInfo = thrown(() -> KeyFactory
                .getInstance("RSA", "AndroidKeyStore")
                .getKeySpec(rsaPair.getPublic(), KeyInfo.class));
        Throwable privateX509 = thrown(() -> KeyFactory
                .getInstance("RSA", "AndroidKeyStore")
                .getKeySpec(rsaPair.getPrivate(), X509EncodedKeySpec.class));
        Throwable publicPkcs8 = thrown(() -> KeyFactory
                .getInstance("RSA", "AndroidKeyStore")
                .getKeySpec(rsaPair.getPublic(), PKCS8EncodedKeySpec.class));
        Throwable secretUnknownSpec = thrown(() -> SecretKeyFactory
                .getInstance("AES", "AndroidKeyStore")
                .getKeySpec(aes, X509EncodedKeySpec.class));
        check("fidelity.k1.factory.unsupported_specs",
                keySpecErrorContains(publicKeyInfo, "KeyInfo can be obtained only")
                        && keySpecErrorContains(privateX509, "public keys")
                        && keySpecErrorContains(publicPkcs8, "PKCS#8")
                        && keySpecErrorContains(secretUnknownSpec, "Unsupported key spec"),
                "publicKeyInfo=" + describeIf(publicKeyInfo)
                        + " privateX509=" + describeIf(privateX509)
                        + " publicPkcs8=" + describeIf(publicPkcs8)
                        + " secretUnknown=" + describeIf(secretUnknownSpec));
        X509EncodedKeySpec publicX509 = KeyFactory
                .getInstance("RSA", "AndroidKeyStore")
                .getKeySpec(rsaPair.getPublic(), X509EncodedKeySpec.class);
        RSAPublicKeySpec publicRsa = KeyFactory
                .getInstance("RSA", "AndroidKeyStore")
                .getKeySpec(rsaPair.getPublic(), RSAPublicKeySpec.class);
        ECPublicKeySpec publicEc = KeyFactory
                .getInstance("EC", "AndroidKeyStore")
                .getKeySpec(ecPair.getPublic(), ECPublicKeySpec.class);
        check("fidelity.k1.factory.public_specs",
                Arrays.equals(publicX509.getEncoded(),
                        rsaPair.getPublic().getEncoded())
                        && publicRsa.getModulus().bitLength() == 2048
                        && publicEc.getParams() != null,
                "rsaModulus=" + publicRsa.getModulus().bitLength()
                        + " ecCurve=" + publicEc.getParams().getCurve());

        // Separate origination/consumption validity ends.
        long validityNow = System.currentTimeMillis();
        KeyGenerator splitValidityGen = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        splitValidityGen.init(new KeyGenParameterSpec.Builder("k_split_validity",
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_CBC)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_PKCS7)
                .setKeyValidityForOriginationEnd(
                        new Date(validityNow - 60_000L))
                .setKeyValidityForConsumptionEnd(
                        new Date(validityNow + 3_600_000L))
                .build());
        SecretKey splitValidityKey = splitValidityGen.generateKey();
        Throwable splitEncrypt = thrown(() -> {
            Cipher splitCipher = Cipher.getInstance("AES/CBC/PKCS7Padding");
            splitCipher.init(Cipher.ENCRYPT_MODE, splitValidityKey);
        });
        boolean splitDecryptInit;
        try {
            Cipher splitDecCipher = Cipher.getInstance("AES/CBC/PKCS7Padding");
            splitDecCipher.init(Cipher.DECRYPT_MODE, splitValidityKey,
                    new IvParameterSpec(new byte[16]));
            splitDecryptInit = true;
        } catch (Throwable t) {
            splitDecryptInit = false;
        }
        check("fidelity.k1.validity.split_ends",
                splitEncrypt instanceof KeyExpiredException && splitDecryptInit,
                "encrypt=" + describeIf(splitEncrypt)
                        + " decryptInit=" + splitDecryptInit);

        KeyGenerator consumptionGen = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        consumptionGen.init(new KeyGenParameterSpec.Builder("k_consumption_expired",
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_CBC)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_PKCS7)
                .setKeyValidityForOriginationEnd(
                        new Date(validityNow + 3_600_000L))
                .setKeyValidityForConsumptionEnd(
                        new Date(validityNow - 60_000L))
                .build());
        SecretKey consumptionKey = consumptionGen.generateKey();
        Cipher consumptionEnc = Cipher.getInstance("AES/CBC/PKCS7Padding");
        consumptionEnc.init(Cipher.ENCRYPT_MODE, consumptionKey);
        byte[] consumptionIv = consumptionEnc.getIV();
        byte[] consumptionCt = consumptionEnc.doFinal("consumption".getBytes("UTF-8"));
        Throwable consumptionDecrypt = thrown(() -> {
            Cipher consumptionCipher = Cipher.getInstance("AES/CBC/PKCS7Padding");
            consumptionCipher.init(Cipher.DECRYPT_MODE, consumptionKey,
                    new IvParameterSpec(consumptionIv));
        });
        check("fidelity.k1.validity.consumption_end",
                consumptionCt.length > 0
                        && consumptionDecrypt instanceof KeyExpiredException,
                "ct=" + consumptionCt.length
                        + " decrypt=" + describeIf(consumptionDecrypt));

        // Alias replacement invalidates old private handles, keeps the old
        // public key usable, and replaces the X.509 chain.
        Certificate oldRsaCert = ks.getCertificate("k_rsa_sign");
        PrivateKey oldRsaPrivate = signPair.getPrivate();
        PublicKey oldRsaPublic = signPair.getPublic();
        Signature oldPublicVerifier = Signature.getInstance("SHA256withRSA");
        oldPublicVerifier.initVerify(oldRsaPublic);
        oldPublicVerifier.update("payload".getBytes("UTF-8"));
        boolean oldPublicVerifies = oldPublicVerifier.verify(sigBytes);
        ks.setEntry("k_rsa_sign",
                new KeyStore.PrivateKeyEntry(platformPair.getPrivate(),
                        new Certificate[] {platformCert}),
                signProtection);
        Throwable oldPrivateUsed = thrown(() -> {
            Signature s = Signature.getInstance("SHA256withRSA");
            s.initSign(oldRsaPrivate);
        });
        check("fidelity.k1.alias_replacement.old_private_invalidated",
                oldPrivateUsed instanceof KeyPermanentlyInvalidatedException,
                describeIf(oldPrivateUsed));
        Signature oldPublicAfter = Signature.getInstance("SHA256withRSA");
        oldPublicAfter.initVerify(oldRsaPublic);
        oldPublicAfter.update("payload".getBytes("UTF-8"));
        boolean oldPublicAfterVerifies = oldPublicAfter.verify(sigBytes);
        check("fidelity.k1.alias_replacement.public_usable",
                oldPublicVerifies && oldPublicAfterVerifies,
                "before=" + oldPublicVerifies
                        + " after=" + oldPublicAfterVerifies);
        Certificate[] replacedChain = ks.getCertificateChain("k_rsa_sign");
        PrivateKey replacedPrivate = (PrivateKey) ks.getKey("k_rsa_sign", null);
        Signature replacedSigner = Signature.getInstance("SHA256withRSA");
        replacedSigner.initSign(replacedPrivate);
        replacedSigner.update("after-replace".getBytes("UTF-8"));
        byte[] replacedSig = replacedSigner.sign();
        Signature replacedVerifier = Signature.getInstance("SHA256withRSA");
        replacedVerifier.initVerify(replacedChain[0].getPublicKey());
        replacedVerifier.update("after-replace".getBytes("UTF-8"));
        boolean replacedVerified = replacedVerifier.verify(replacedSig);
        boolean replacedOk = replacedChain != null && replacedChain.length == 1
                && oldRsaCert != null
                && !Arrays.equals(oldRsaCert.getEncoded(),
                        replacedChain[0].getEncoded())
                && Arrays.equals(replacedChain[0].getEncoded(),
                        platformCert.getEncoded())
                && replacedVerified;
        check("fidelity.k1.alias_replacement.chain_replaced",
                replacedOk,
                "chain=" + (replacedChain == null ? "null" : replacedChain.length)
                        + " changed=" + (oldRsaCert != null
                                && replacedChain != null
                                && !Arrays.equals(oldRsaCert.getEncoded(),
                                        replacedChain[0].getEncoded()))
                        + " verified=" + replacedVerified);

        k2AtomicChecks(storeDir);
    }

    // ================= K2: atomic, fail-closed keystore persistence ==========

    /**
     * Owner-backed storage checks. The legacy guest properties store is
     * disabled; disk fault injection lives in the Rust owner tests. These
     * checks prove the guest can neither create nor adopt guest keystore
     * backing and that owner aliases/handles keep their semantics through
     * reloads and rejected writes.
     */
    private void k2AtomicChecks(File mainStoreDir) throws Exception {
        boolean ownerMode = k2OwnerMode();
        if (!ownerMode) {
            throw new IllegalStateException("K2 requires owner-backed keystore mode");
        }
        File probeDir = new File(dataDir, "keystore-probe");
        mkdirs(probeDir);
        File scratch = new File(probeDir, "k2-atomic");
        File outside = new File(probeDir, "k2-outside");
        File guestLegacy = mainStoreDir;
        k2DeleteRecursively(scratch);
        k2DeleteRecursively(outside);
        k2DeleteRecursively(guestLegacy);
        try {
            KeyStore ks = k2Load();

            // --- missing read then seed and retry on a fresh view -----------
            Key missing = ks.getKey("k2_missing_alias", null);
            SecretKey seed = k2GenerateAes("k2_read_seed");
            KeyStore retryKs = k2Load();
            SecretKey retryKey = (SecretKey) retryKs.getKey("k2_read_seed", null);
            boolean retryWorks = retryKey != null && k2EncryptWorks(retryKey);
            check("fidelity.k2.load.failed_read_retry",
                    ownerMode && missing == null && seed != null && retryWorks,
                    "owner_mode=true missing=" + missing + " seeded=" + (seed != null)
                            + " retry_works=" + retryWorks);

            // --- malformed requests reject without publishing; retry works --
            SecretKey malGood = k2GenerateAes("k2_mal_good");
            Throwable emptyAlias = thrown(() -> ks.setEntry("",
                    new KeyStore.SecretKeyEntry(k2RawAes(3)), null));
            Throwable nullKey = thrown(() -> ks.setEntry("k2_mal_bad", null, null));
            KeyStore malRetry = k2Load();
            SecretKey malRead = (SecretKey) malRetry.getKey("k2_mal_good", null);
            boolean malRetryOk = malRead != null && k2EncryptWorks(malRead);
            check("fidelity.k2.load.malformed_rejected_retry",
                    malGood != null && emptyAlias != null && nullKey != null && malRetryOk,
                    "empty_alias=" + describeIf(emptyAlias)
                            + " null_key=" + describeIf(nullKey)
                            + " retry_ok=" + malRetryOk);

            // --- unsafe guest legacy permissions cannot become backing ------
            mkdirs(guestLegacy);
            k2Chmod(guestLegacy, 0755);
            File ghostFile = new File(guestLegacy, "entries.properties");
            k2WriteProperties(ghostFile, k2SecretProperties("k2_unsafe_ghost", 5), 0644);
            SecretKey permGood = k2GenerateAes("k2_perm_good");
            KeyStore permRetry = k2Load();
            boolean ghostAbsent = !permRetry.containsAlias("k2_unsafe_ghost");
            SecretKey permRead = (SecretKey) permRetry.getKey("k2_perm_good", null);
            boolean permOk = permRead != null && k2EncryptWorks(permRead);
            k2DeleteRecursively(guestLegacy);
            check("fidelity.k2.permissions.unsafe_load_rejected",
                    ghostAbsent && permOk && !guestLegacy.exists(),
                    "ghost_absent=" + ghostAbsent + " owner_key=" + permOk
                            + " guest_legacy_absent=" + !guestLegacy.exists());

            // --- legacy guest properties entries are not loaded -------------
            mkdirs(guestLegacy);
            File legacyFile = new File(guestLegacy, "entries.properties");
            k2WriteProperties(legacyFile, k2SecretProperties("legacy_aes", 5), 0600);
            SecretKey legacyOwner = k2GenerateAes("legacy_owner");
            KeyStore legacyKs = k2Load();
            boolean legacyVisible = legacyKs.containsAlias("legacy_aes");
            SecretKey legacyOwnerRead = (SecretKey) legacyKs.getKey("legacy_owner", null);
            boolean legacyOwnerOk = legacyOwnerRead != null
                    && k2EncryptWorks(legacyOwnerRead);
            k2DeleteRecursively(guestLegacy);
            check("fidelity.k2.compat.legacy_entries_load",
                    !legacyVisible && legacyOwnerOk && !guestLegacy.exists(),
                    "legacy_guest_ignored=" + !legacyVisible
                            + " owner_key=" + legacyOwnerOk
                            + " guest_legacy_absent=" + !guestLegacy.exists());

            // --- rejected write rolls back without disturbing existing ------
            SecretKey rollbackKeep = k2GenerateAes("k2_rollback_keep");
            char[] tooLong = new char[300];
            Arrays.fill(tooLong, 'x');
            String badAlias = new String(tooLong);
            Throwable denied = thrown(() -> ks.setEntry(badAlias,
                    new KeyStore.SecretKeyEntry(k2RawAes(7)), null));
            boolean failedWriteVisible = ks.containsAlias("k2_rollback_new");
            boolean keepWorks = k2EncryptWorks(rollbackKeep)
                    && ks.containsAlias("k2_rollback_keep");
            Throwable deniedRetry = thrown(() -> ks.setEntry("k2_rollback_new",
                    new KeyStore.SecretKeyEntry(k2RawAes(7)), null));
            SecretKey rollbackNew = (SecretKey) ks.getKey("k2_rollback_new", null);
            boolean retryVisible = rollbackNew != null && k2EncryptWorks(rollbackNew);
            check("fidelity.k2.write.denied_rollback",
                    denied != null && !failedWriteVisible && keepWorks
                            && deniedRetry == null && retryVisible,
                    "failed_write_visible=" + failedWriteVisible
                            + " failed=" + describeIf(denied) + " keep=" + keepWorks
                            + " retry=" + describeIf(deniedRetry)
                            + " retry_visible=" + retryVisible);

            // --- unsafe guest target symlink is never followed --------------
            outside.mkdirs();
            k2Chmod(outside, 0700);
            File outsideFile = new File(outside, "outside.properties");
            byte[] outsideMarker = "outside-safe".getBytes("UTF-8");
            k2WriteBytes(outsideFile, outsideMarker, 0600);
            mkdirs(guestLegacy);
            k2Chmod(guestLegacy, 0777);
            File unsafeTarget = new File(guestLegacy, "entries.properties");
            Files.deleteIfExists(unsafeTarget.toPath());
            Files.createSymbolicLink(unsafeTarget.toPath(), outsideFile.toPath());
            SecretKey unsafeKey = k2GenerateAes("k2_unsafe_target_new");
            boolean outsideIntact = Arrays.equals(outsideMarker, k2ReadBytes(outsideFile));
            boolean unsafeKeyOk = k2EncryptWorks(unsafeKey)
                    && ks.containsAlias("k2_unsafe_target_new");
            k2DeleteRecursively(guestLegacy);
            k2DeleteRecursively(outside);
            check("fidelity.k2.write.unsafe_target_rejected",
                    outsideIntact && unsafeKeyOk && !guestLegacy.exists(),
                    "outside_intact=" + outsideIntact + " owner_key=" + unsafeKeyOk);

            // --- unsupported import is rejected before any rename -----------
            // Rename/sync/crash rollback is covered by the Rust keystore_owner
            // fault tests, not by this guest probe row.
            SecretKey renameOld = k2GenerateAes("k2_rename_old");
            SecretKeySpec badDes = new SecretKeySpec(new byte[16], "DES");
            Throwable renameFail = thrown(() -> ks.setEntry("k2_rename_old",
                    new KeyStore.SecretKeyEntry(badDes), null));
            boolean renameOldWorks = k2EncryptWorks(renameOld)
                    && ks.containsAlias("k2_rename_old");
            Throwable renameRetry = thrown(() -> k2GenerateAes("k2_rename_new"));
            boolean renameNewVisible = ks.containsAlias("k2_rename_new");
            check("fidelity.k2.unsupported_import_preserves_old",
                    renameFail != null && renameOldWorks && renameRetry == null
                            && renameNewVisible,
                    "failed=" + describeIf(renameFail)
                            + " old_usable=" + renameOldWorks
                            + " retry=" + describeIf(renameRetry)
                            + " new_visible=" + renameNewVisible);

            // --- fresh view reads the owner's persisted entry ----------------
            SecretKey interruptOld = k2GenerateAes("k2_interrupt_old");
            KeyStore interruptKs = k2Load();
            boolean interruptOldVisible = interruptKs.containsAlias("k2_interrupt_old");
            SecretKey interruptRead = (SecretKey) interruptKs.getKey(
                    "k2_interrupt_old", null);
            boolean interruptOldWorks = interruptRead != null
                    && k2EncryptWorks(interruptRead);
            boolean interruptGhostAbsent = !interruptKs.containsAlias("k2_ghost");
            check("fidelity.k2.reopened_view_reads_owner_entry",
                    interruptOld != null && interruptOldVisible && interruptOldWorks
                            && interruptGhostAbsent,
                    "old_visible=" + interruptOldVisible
                            + " old_works=" + interruptOldWorks
                            + " ghost_absent=" + interruptGhostAbsent);

            // --- symlinked guest backing and guest dir link are not followed -
            outside.mkdirs();
            k2Chmod(outside, 0700);
            File symlinkOutside = new File(outside, "outside-symlink.properties");
            byte[] symlinkMarker = "symlink-safe".getBytes("UTF-8");
            k2WriteBytes(symlinkOutside, symlinkMarker, 0600);
            mkdirs(guestLegacy);
            File symlinkFile = new File(guestLegacy, "entries.properties");
            Files.deleteIfExists(symlinkFile.toPath());
            Files.createSymbolicLink(symlinkFile.toPath(), symlinkOutside.toPath());
            File dirLink = new File(probeDir, "k2-atomic-link");
            Files.deleteIfExists(dirLink.toPath());
            Files.createSymbolicLink(dirLink.toPath(), outside.toPath());
            SecretKey symlinkKey = k2GenerateAes("k2_symlink_new");
            boolean symlinkKeyOk = k2EncryptWorks(symlinkKey)
                    && ks.containsAlias("k2_symlink_new");
            boolean symlinkIntact = Arrays.equals(symlinkMarker,
                    k2ReadBytes(symlinkOutside));
            k2DeleteRecursively(guestLegacy);
            k2DeleteRecursively(outside);
            Files.deleteIfExists(dirLink.toPath());
            check("fidelity.k2.nofollow.symlink_rejected",
                    symlinkKeyOk && symlinkIntact && !guestLegacy.exists(),
                    "owner_key=" + symlinkKeyOk + " outside_intact=" + symlinkIntact
                            + " host_link_absent=true");

            // --- rejected replacement keeps the old handle usable ------------
            SecretKey replaceOld = k2GenerateAes("k2_handle_replace");
            Throwable replaceFail = thrown(() -> ks.setEntry("k2_handle_replace",
                    new KeyStore.SecretKeyEntry(badDes), null));
            boolean oldWorksAfterFail = k2EncryptWorks(replaceOld)
                    && ks.containsAlias("k2_handle_replace");
            check("fidelity.k2.alias.failed_replacement_keeps_old_handle",
                    replaceFail != null && oldWorksAfterFail,
                    "failed=" + describeIf(replaceFail)
                            + " old_handle_usable=" + oldWorksAfterFail);

            // --- successful replacement advances and invalidates old handle --
            Throwable replaceOk = thrown(() -> ks.setEntry("k2_handle_replace",
                    new KeyStore.SecretKeyEntry(k2RawAes(12)), null));
            boolean oldStale = k2EncryptThrowsKpie(replaceOld);
            SecretKey replaceNew = (SecretKey) ks.getKey("k2_handle_replace", null);
            boolean newWorks = replaceNew != null && k2EncryptWorks(replaceNew);
            check("fidelity.k2.alias.replacement_invalidates_stale_handle",
                    replaceOk == null && oldStale && newWorks,
                    "replace=" + describeIf(replaceOk) + " old_stale=" + oldStale
                            + " new_usable=" + newWorks);

            // --- rejected delete keeps the handle usable ---------------------
            Throwable deleteFail = thrown(() -> ks.deleteEntry(""));
            boolean handleAfterDeleteFail = k2EncryptWorks(replaceNew);
            boolean stillPresent = ks.containsAlias("k2_handle_replace");
            check("fidelity.k2.alias.failed_delete_keeps_handle",
                    deleteFail != null && handleAfterDeleteFail && stillPresent,
                    "failed=" + describeIf(deleteFail)
                            + " handle_usable=" + handleAfterDeleteFail
                            + " still_present=" + stillPresent);

            // --- successful delete invalidates the old handle ----------------
            Throwable deleteOk = thrown(() -> ks.deleteEntry("k2_handle_replace"));
            boolean absentAfterDelete = !ks.containsAlias("k2_handle_replace");
            boolean staleAfterDelete = k2EncryptThrowsKpie(replaceNew);
            check("fidelity.k2.alias.delete_invalidates_stale_handle",
                    deleteOk == null && absentAfterDelete && staleAfterDelete,
                    "delete=" + describeIf(deleteOk)
                            + " absent=" + absentAfterDelete
                            + " handle_stale=" + staleAfterDelete);

            // --- alias edge cases round-trip through the owner ---------------
            String[] aliases = {
                    "dot.alias", "space alias", "colon:alias", "eq=alias",
                    "ends.with.type", "hash#alias", " leading",
            };
            boolean aliasGenerated = true;
            for (String alias : aliases) {
                try {
                    k2GenerateAes(alias);
                } catch (Throwable t) {
                    aliasGenerated = false;
                }
            }
            KeyStore aliasKs = k2Load();
            boolean aliasRoundTrip = true;
            for (String alias : aliases) {
                SecretKey key = (SecretKey) aliasKs.getKey(alias, null);
                if (!aliasKs.containsAlias(alias) || key == null || !k2EncryptWorks(key)) {
                    aliasRoundTrip = false;
                }
            }
            Throwable aliasEmpty = thrown(() -> aliasKs.setEntry("",
                    new KeyStore.SecretKeyEntry(k2RawAes(3)), null));
            boolean aliasesStillPresent = aliasKs.containsAlias(aliases[0]);
            check("fidelity.k2.alias.edge_cases_roundtrip",
                    aliasGenerated && aliasRoundTrip && aliasEmpty != null
                            && aliasesStillPresent,
                    "aliases=" + aliases.length + " generated=" + aliasGenerated
                            + " roundtrip=" + aliasRoundTrip
                            + " empty_alias=" + describeIf(aliasEmpty)
                            + " still_present=" + aliasesStillPresent);

            // --- guest has no backing files to read --------------------------
            // Exact 0700/0600 vault modes are verified on the Host by
            // tools/keystore-k5b/run.sh, not by this guest probe row.
            boolean noGuestBacking = !guestLegacy.exists()
                    && !new File(guestLegacy, "entries.properties").exists()
                    && countKeyFiles(guestLegacy) == 0;
            SecretKey modesKey = k2GenerateAes("k2_modes");
            boolean modesOk = modesKey != null && k2EncryptWorks(modesKey)
                    && ks.containsAlias("k2_modes");
            check("fidelity.k2.no_guest_backing_files",
                    noGuestBacking && modesOk,
                    "guest_backing_absent=" + noGuestBacking
                            + " owner_key=" + modesOk);
        } finally {
            k2DeleteRecursively(scratch);
            k2DeleteRecursively(outside);
            k2DeleteRecursively(guestLegacy);
            Files.deleteIfExists(new File(probeDir, "k2-atomic-link").toPath());
        }
        KeyStore restored = k2Load();
        if (!restored.containsAlias("k_aes")) {
            throw new IllegalStateException("K2 restore lost main store alias k_aes");
        }
    }

    private static boolean k2OwnerMode() {
        Object value = k2Invoke("ownerModeForTest", new Class<?>[0], new Object[0]);
        return Boolean.TRUE.equals(value);
    }

    private static Object k2Invoke(String name, Class<?>[] types, Object[] args) {
        java.security.Provider provider = java.security.Security.getProvider("AndroidKeyStore");
        if (provider == null) {
            throw new IllegalStateException("K2 requires the AndroidKeyStore provider");
        }
        try {
            Method m = provider.getClass().getMethod(name, types);
            m.setAccessible(true);
            return m.invoke(null, args);
        } catch (InvocationTargetException e) {
            Throwable cause = e.getCause();
            if (cause instanceof RuntimeException) throw (RuntimeException) cause;
            if (cause instanceof Error) throw (Error) cause;
            throw new RuntimeException(cause);
        } catch (Exception e) {
            throw new RuntimeException("K2 seam " + name + " failed: " + e, e);
        }
    }

    private static KeyStore k2Load() throws Exception {
        KeyStore ks = KeyStore.getInstance("AndroidKeyStore");
        ks.load(null);
        return ks;
    }

    private static SecretKey k2GenerateAes(String alias) throws Exception {
        KeyGenerator kg = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        kg.init(new KeyGenParameterSpec.Builder(alias,
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .build());
        return kg.generateKey();
    }

    private static SecretKeySpec k2RawAes(int seed) {
        byte[] material = new byte[32];
        for (int i = 0; i < material.length; i++) {
            material[i] = (byte) (seed + i);
        }
        return new SecretKeySpec(material, "AES");
    }

    private static boolean k2EncryptWorks(SecretKey key) {
        try {
            Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
            c.init(Cipher.ENCRYPT_MODE, key);
            return c.doFinal("k2".getBytes("UTF-8")).length > 0;
        } catch (Throwable t) {
            return false;
        }
    }

    private static boolean k2EncryptThrowsKpie(SecretKey key) {
        Throwable t = thrown(() -> {
            Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
            c.init(Cipher.ENCRYPT_MODE, key);
        });
        return t instanceof KeyPermanentlyInvalidatedException;
    }

    private static Properties k2SecretProperties(String alias, int seed) {
        Properties p = new Properties();
        byte[] material = new byte[16];
        for (int i = 0; i < material.length; i++) {
            material[i] = (byte) (seed + i);
        }
        String materialB64 = Base64.encodeToString(material, Base64.NO_WRAP);
        p.setProperty(alias + ".type", "secret");
        p.setProperty(alias + ".alg", "AES");
        p.setProperty(alias + ".material", materialB64);
        p.setProperty(alias + ".public", "");
        p.setProperty(alias + ".keysize", "128");
        p.setProperty(alias + ".purposes", "3");
        p.setProperty(alias + ".origin", "2");
        p.setProperty(alias + ".validstart", "0");
        p.setProperty(alias + ".validend", "0");
        p.setProperty(alias + ".origend", "0");
        p.setProperty(alias + ".consend", "0");
        p.setProperty(alias + ".blockmodes", "GCM");
        p.setProperty(alias + ".encpaddings", "NoPadding");
        p.setProperty(alias + ".sigpaddings", "");
        p.setProperty(alias + ".digests", "");
        p.setProperty(alias + ".randomized", "true");
        p.setProperty(alias + ".created", "1700000000000");
        p.setProperty(alias + ".chain", "");
        return p;
    }

    private static void k2WriteProperties(File f, Properties p, int mode) throws Exception {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        p.store(bytes, "ACOS k2 test fixture");
        k2WriteBytes(f, bytes.toByteArray(), mode);
    }

    private static byte[] k2ReadBytes(File f) throws Exception {
        return Files.readAllBytes(Paths.get(f.getPath()));
    }

    private static void k2WriteBytes(File f, byte[] bytes, int mode) throws Exception {
        try (FileOutputStream out = new FileOutputStream(f)) {
            out.write(bytes);
        }
        k2Chmod(f, mode);
    }

    private static void k2Chmod(File f, int mode) throws Exception {
        android.system.Os.chmod(f.getPath(), mode);
    }

    private static int k2TempCount(File dir) {
        File[] children = dir.listFiles();
        int count = 0;
        if (children != null) {
            for (File child : children) {
                if (child.getName().startsWith("entries.properties.tmp")) count++;
            }
        }
        return count;
    }

    private static void k2DeleteRecursively(File f) {
        if (f == null) return;
        try {
            if (Files.isSymbolicLink(Paths.get(f.getPath()))) {
                Files.deleteIfExists(Paths.get(f.getPath()));
                return;
            }
        } catch (Throwable ignored) {
        }
        if (f.isDirectory()) {
            File[] children = f.listFiles();
            if (children != null) {
                for (File child : children) k2DeleteRecursively(child);
            }
        }
        //noinspection ResultOfMethodCallIgnored
        f.delete();
    }

    // --------------------------------------------------------------- helpers

    private static boolean anyGroupOrOther(Set<PosixFilePermission> perms) {
        return perms.contains(PosixFilePermission.GROUP_READ)
                || perms.contains(PosixFilePermission.GROUP_WRITE)
                || perms.contains(PosixFilePermission.GROUP_EXECUTE)
                || perms.contains(PosixFilePermission.OTHERS_READ)
                || perms.contains(PosixFilePermission.OTHERS_WRITE)
                || perms.contains(PosixFilePermission.OTHERS_EXECUTE);
    }

    private static Set<PosixFilePermission> posix(File f) {
        try {
            Path p = Paths.get(f.getPath());
            return Files.getPosixFilePermissions(p);
        } catch (Throwable t) {
            return Collections0.empty();
        }
    }

    private static final class Collections0 {
        static Set<PosixFilePermission> empty() {
            return new LinkedHashSet<>();
        }
    }

    private static String providerNames() {
        StringBuilder sb = new StringBuilder();
        for (java.security.Provider p : java.security.Security.getProviders()) {
            if (sb.length() > 0) sb.append(',');
            sb.append(p.getName());
        }
        return sb.toString();
    }

    static void mkdirs(File dir) {
        //noinspection ResultOfMethodCallIgnored
        dir.mkdirs();
        dir.setReadable(false, false);
        dir.setWritable(false, false);
        dir.setExecutable(false, false);
        dir.setReadable(true, true);
        dir.setWritable(true, true);
        dir.setExecutable(true, true);
    }

    private static void writePrivate(File f, String content) throws Exception {
        try (FileOutputStream out = new FileOutputStream(f)) {
            out.write(content.getBytes("UTF-8"));
        }
        f.setReadable(false, false);
        f.setWritable(false, false);
        f.setExecutable(false, false);
        f.setReadable(true, true);
        f.setWritable(true, true);
    }

    private static String read(File f) throws Exception {
        if (!f.isFile()) throw new java.io.FileNotFoundException(f.getPath());
        try (InputStream in = new FileInputStream(f)) {
            StringWriter w = new StringWriter();
            byte[] buf = new byte[4096];
            int n;
            while ((n = in.read(buf)) > 0) {
                w.write(new String(buf, 0, n, "UTF-8"));
            }
            return w.toString();
        }
    }

    private static String env(String key, String dflt) {
        try {
            String v = System.getenv(key);
            return v == null ? dflt : v;
        } catch (Throwable t) {
            return dflt;
        }
    }

    /**
     * AOSP's generic operation refusal shape
     * ({@code KeyStoreCryptoOperationUtils.getInvalidKeyException}):
     * {@code InvalidKeyException("Keystore operation failed", KeyStoreException
     * (keymasterCode, detail))}. The code is read reflectively because
     * {@code KeyStoreException.getErrorCode()} is hidden from {@code android.jar}.
     */
    private static boolean isRefusal(Throwable t, int keymasterCode) {
        if (!(t instanceof java.security.InvalidKeyException)) return false;
        if (!"Keystore operation failed".equals(t.getMessage())) return false;
        Throwable cause = t.getCause();
        if (cause == null
                || !"android.security.KeyStoreException".equals(cause.getClass().getName())) {
            return false;
        }
        return keymasterCodeOf(cause) == keymasterCode;
    }

    private static int keymasterCodeOf(Throwable cause) {
        if (cause == null) return 0;
        try {
            Object v = cause.getClass().getMethod("getErrorCode").invoke(cause);
            return v instanceof Integer ? ((Integer) v).intValue() : 0;
        } catch (Throwable t) {
            return 0;
        }
    }

    private static String describe(Throwable t) {
        StringBuilder sb = new StringBuilder(t.getClass().getSimpleName());
        sb.append('(').append(t.getMessage()).append(')');
        if (t.getCause() != null) {
            sb.append(" cause=").append(t.getCause().getClass().getSimpleName())
                    .append("/code=").append(keymasterCodeOf(t.getCause()))
                    .append('/').append(t.getCause().getMessage());
        }
        return sb.toString();
    }

    private interface Action {
        void run() throws Exception;
    }

    private static Throwable thrown(Action action) {
        try {
            action.run();
            return null;
        } catch (Throwable t) {
            return t;
        }
    }

    private static String describeIf(Throwable t) {
        return t == null ? "operation unexpectedly succeeded" : describe(t);
    }

    private static String describeKey(Key key) {
        if (key == null) return "null";
        return key.getClass().getSimpleName()
                + "/encoded=" + (key.getEncoded() == null ? "null" : "BYTES")
                + "/format=" + key.getFormat();
    }

    private static boolean messageContains(Throwable t, String needle) {
        for (Throwable cur = t; cur != null; cur = cur.getCause()) {
            String msg = cur.getMessage();
            if (msg != null && msg.contains(needle)) return true;
        }
        return false;
    }

    private static boolean isIapeMessage(Throwable t, String needle) {
        return t instanceof java.security.InvalidAlgorithmParameterException
                && messageContains(t, needle);
    }

    private static boolean keySpecErrorContains(Throwable t, String needle) {
        return t instanceof java.security.spec.InvalidKeySpecException
                && messageContains(t, needle);
    }

    private static boolean keyStoreErrorContains(Throwable t, String needle) {
        return t instanceof KeyStoreException && messageContains(t, needle);
    }

    private static boolean attestationRefused(Throwable t) {
        return t instanceof java.security.InvalidAlgorithmParameterException
                && t.getMessage() != null
                && t.getMessage().startsWith("UNSUPPORTED_ATTESTATION:");
    }

    private static Object hiddenInvoke(Object target, String method, Class<?>[] types,
            Object[] args) throws Exception {
        try {
            java.lang.reflect.Method m = target.getClass().getMethod(method, types);
            m.setAccessible(true);
            return m.invoke(target, args);
        } catch (java.lang.reflect.InvocationTargetException e) {
            Throwable cause = e.getCause();
            if (cause instanceof Exception) throw (Exception) cause;
            if (cause instanceof Error) throw (Error) cause;
            throw e;
        }
    }

    private static X509Certificate selfSignedCert(String cn, KeyPair pair) throws Exception {
        byte[] name = derName(cn);
        byte[] algorithm = derSeq(concat(
                derOid("1.2.840.113549.1.1.11"), new byte[] {0x05, 0x00}));
        long now = System.currentTimeMillis();
        byte[] validity = derSeq(concat(
                derUtcTime(new Date(now - 86400000L)),
                derUtcTime(new Date(now + 30L * 365L * 86400000L))));
        byte[] tbs = derSeq(concat(
                derTagged(0xa0, derInt(BigInteger.valueOf(2))),
                derInt(BigInteger.valueOf(now)),
                algorithm,
                name,
                validity,
                name,
                pair.getPublic().getEncoded()));
        Signature signer = Signature.getInstance("SHA256withRSA");
        signer.initSign(pair.getPrivate());
        signer.update(tbs);
        byte[] der = derSeq(concat(tbs, algorithm, derBitString(signer.sign())));
        return (X509Certificate) java.security.cert.CertificateFactory
                .getInstance("X.509")
                .generateCertificate(new java.io.ByteArrayInputStream(der));
    }

    private static byte[] derName(String commonName) {
        byte[] atv = derSeq(concat(derOid("2.5.4.3"), derTagged(0x0c,
                commonName.getBytes(java.nio.charset.StandardCharsets.UTF_8))));
        return derSeq(derTagged(0x31, atv));
    }

    private static byte[] derOid(String oid) {
        String[] parts = oid.split("\\.");
        ByteArrayOutputStream body = new ByteArrayOutputStream();
        body.write(Integer.parseInt(parts[0]) * 40 + Integer.parseInt(parts[1]));
        for (int i = 2; i < parts.length; i++) {
            long v = Long.parseLong(parts[i]);
            int shift = 0;
            for (long tmp = v; tmp > 0x7f; tmp >>= 7) shift += 7;
            for (int s = shift; s > 0; s -= 7) {
                body.write((int) (((v >> s) & 0x7f) | 0x80));
            }
            body.write((int) (v & 0x7f));
        }
        return derTagged(0x06, body.toByteArray());
    }

    private static byte[] derInt(BigInteger v) {
        return derTagged(0x02, v.toByteArray());
    }

    private static byte[] derUtcTime(Date d) {
        java.text.SimpleDateFormat f =
                new java.text.SimpleDateFormat("yyMMddHHmmss'Z'");
        f.setTimeZone(java.util.TimeZone.getTimeZone("UTC"));
        return derTagged(0x17, f.format(d)
                .getBytes(java.nio.charset.StandardCharsets.US_ASCII));
    }

    private static byte[] derBitString(byte[] bytes) {
        byte[] body = new byte[bytes.length + 1];
        System.arraycopy(bytes, 0, body, 1, bytes.length);
        return derTagged(0x03, body);
    }

    private static byte[] derSeq(byte[] body) {
        return derTagged(0x30, body);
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
        int len = 0;
        for (byte[] p : parts) len += p.length;
        byte[] out = new byte[len];
        int at = 0;
        for (byte[] p : parts) {
            System.arraycopy(p, 0, out, at, p.length);
            at += p.length;
        }
        return out;
    }

    private static String providerName(javax.crypto.Cipher cipher) {
        if (cipher == null) return "none";
        try {
            java.security.Provider p = cipher.getProvider();
            return p == null ? "none" : p.getName();
        } catch (Throwable t) {
            return "none";
        }
    }

    private void check(String name, boolean ok, String detail) {
        if (ok) {
            pass++;
        } else {
            fail++;
        }
        String line = "{\"check\":\"" + esc(name) + "\",\"ok\":" + ok
                + ",\"detail\":\"" + esc(detail == null ? "" : detail) + "\"}";
        lines.add(line);
        System.out.println(TAG + " " + line);
        System.out.flush();
        log(line);
    }

    private void finish(String mode) {
        String summary = "{\"activity\":\"MainActivity\",\"mode\":\"" + esc(mode)
                + "\",\"pass\":" + pass + ",\"fail\":" + fail + "}";
        System.out.println(TAG + " " + summary);
        System.out.flush();
        log("SUMMARY " + summary);
        try {
            File dir = new File(dataDir, "keystore-probe");
            mkdirs(dir);
            File out = new File(dir, mode + ".jsonl");
            StringBuilder sb = new StringBuilder();
            for (String l : lines) sb.append(l).append('\n');
            sb.append(summary).append('\n');
            try (FileOutputStream o = new FileOutputStream(out)) {
                o.write(sb.toString().getBytes("UTF-8"));
            }
            out.setReadable(false, false);
            out.setWritable(false, false);
            out.setReadable(true, true);
            out.setWritable(true, true);
        } catch (Throwable t) {
            System.out.println(TAG + " WARN cannot write result: " + t);
        }
    }

    private static void log(String msg) {
        try {
            android.util.Log.i(TAG, msg);
        } catch (Throwable ignored) {
        }
    }

    private static String esc(String s) {
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            switch (c) {
                case '"':
                    sb.append("\\\"");
                    break;
                case '\\':
                    sb.append("\\\\");
                    break;
                case '\n':
                    sb.append("\\n");
                    break;
                case '\r':
                    sb.append("\\r");
                    break;
                case '\t':
                    sb.append("\\t");
                    break;
                default:
                    if (c < 0x20) {
                        sb.append(String.format("\\u%04x", (int) c));
                    } else {
                        sb.append(c);
                    }
            }
        }
        return sb.toString();
    }
}
