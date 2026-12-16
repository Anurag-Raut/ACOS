import com.android.tools.smali.dexlib2.HiddenApiRestriction;
import com.android.tools.smali.dexlib2.Opcode;
import com.android.tools.smali.dexlib2.Opcodes;
import com.android.tools.smali.dexlib2.builder.MethodImplementationBuilder;
import com.android.tools.smali.dexlib2.builder.MutableMethodImplementation;
import com.android.tools.smali.dexlib2.builder.instruction.BuilderInstruction10x;
import com.android.tools.smali.dexlib2.builder.instruction.BuilderInstruction11x;
import com.android.tools.smali.dexlib2.builder.instruction.BuilderInstruction22c;
import com.android.tools.smali.dexlib2.builder.instruction.BuilderInstruction35c;
import com.android.tools.smali.dexlib2.dexbacked.DexBackedDexFile;
import com.android.tools.smali.dexlib2.iface.Annotation;
import com.android.tools.smali.dexlib2.iface.ClassDef;
import com.android.tools.smali.dexlib2.iface.Field;
import com.android.tools.smali.dexlib2.iface.Method;
import com.android.tools.smali.dexlib2.iface.MethodImplementation;
import com.android.tools.smali.dexlib2.iface.MethodParameter;
import com.android.tools.smali.dexlib2.iface.reference.FieldReference;
import com.android.tools.smali.dexlib2.iface.reference.MethodReference;
import com.android.tools.smali.dexlib2.iface.reference.Reference;
import com.android.tools.smali.dexlib2.immutable.reference.ImmutableFieldReference;
import com.android.tools.smali.dexlib2.immutable.reference.ImmutableMethodReference;
import com.android.tools.smali.dexlib2.writer.io.FileDataStore;
import com.android.tools.smali.dexlib2.writer.pool.DexPool;

import java.io.File;
import java.io.FileOutputStream;
import java.io.OutputStream;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.Set;

public final class PatchFramework {
    private static final String HELPER = "Landroid/graphics/HardwareBitmapOverlay;";
    private static final ImmutableMethodReference SOFTWARE_COPY = new ImmutableMethodReference(
            HELPER, "softwareCopy",
            Arrays.asList("Landroid/graphics/Bitmap;"), "Landroid/graphics/Bitmap;");
    private static final ImmutableMethodReference ON_RECYCLE = new ImmutableMethodReference(
            HELPER, "onRecycle", Arrays.asList("Landroid/graphics/Bitmap;"), "V");

    private static MethodImplementation replaceGetNativeInstance() {
        MethodImplementationBuilder b = new MethodImplementationBuilder(4);
        b.addInstruction(new BuilderInstruction35c(Opcode.INVOKE_STATIC, 1, 3, 0, 0, 0, 0,
                SOFTWARE_COPY));
        b.addInstruction(new BuilderInstruction11x(Opcode.MOVE_RESULT_OBJECT, 0));
        b.addInstruction(new BuilderInstruction22c(Opcode.IGET_WIDE, 1, 0,
                new ImmutableFieldReference("Landroid/graphics/Bitmap;", "mNativePtr", "J")));
        b.addInstruction(new BuilderInstruction11x(Opcode.RETURN_WIDE, 1));
        return b.getMethodImplementation();
    }

    private static MethodImplementation prependRecycle(MethodImplementation original) {
        MutableMethodImplementation impl = new MutableMethodImplementation(original);
        int p0 = impl.getRegisterCount() - 1;
        impl.addInstruction(0, new BuilderInstruction35c(Opcode.INVOKE_STATIC, 1, p0, 0, 0, 0, 0,
                ON_RECYCLE));
        return impl;
    }

    private static MethodImplementation noOpThrow() {
        MethodImplementationBuilder b = new MethodImplementationBuilder(2);
        b.addInstruction(new BuilderInstruction10x(Opcode.RETURN_VOID));
        return b.getMethodImplementation();
    }

    private static boolean matches(Method m, String name, List<String> params, String ret) {
        if (!m.getName().equals(name) || !m.getReturnType().equals(ret)) return false;
        List<? extends CharSequence> actual = m.getParameterTypes();
        if (actual.size() != params.size()) return false;
        for (int i = 0; i < params.size(); i++) {
            if (!actual.get(i).toString().equals(params.get(i))) return false;
        }
        return true;
    }

    private static ClassDef patchClass(ClassDef cls) {
        if (!cls.getType().equals("Landroid/graphics/Bitmap;")
                && !cls.getType().equals("Landroid/graphics/BaseCanvas;")) {
            return cls;
        }
        boolean bitmap = cls.getType().equals("Landroid/graphics/Bitmap;");
        List<Integer> hits = new ArrayList<>();
        for (Method m : cls.getMethods()) {
            if (bitmap && matches(m, "getNativeInstance", Collections.emptyList(), "J")) {
                hits.add(1);
            } else if (bitmap && matches(m, "recycle", Collections.emptyList(), "V")) {
                hits.add(2);
            } else if (!bitmap && matches(m, "throwIfHwBitmapInSwMode",
                    Collections.singletonList("Landroid/graphics/Bitmap;"), "V")) {
                hits.add(3);
            }
        }
        if (bitmap ? (!hits.contains(1) || !hits.contains(2)) : !hits.contains(3)) {
            throw new IllegalStateException("target method missing in " + cls.getType() + " hits=" + hits);
        }
        return new PatchedClass(cls, bitmap);
    }

    private static final class PatchedClass implements ClassDef {
        final ClassDef d;
        final boolean bitmap;

        PatchedClass(ClassDef d, boolean bitmap) {
            this.d = d;
            this.bitmap = bitmap;
        }

        private Method wrap(Method m) {
            if (bitmap && matches(m, "getNativeInstance", Collections.emptyList(), "J")) {
                return new PatchedMethod(m, replaceGetNativeInstance());
            }
            if (bitmap && matches(m, "recycle", Collections.emptyList(), "V")) {
                MethodImplementation orig = m.getImplementation();
                if (orig == null) throw new IllegalStateException("recycle has no code");
                return new PatchedMethod(m, prependRecycle(orig));
            }
            if (!bitmap && matches(m, "throwIfHwBitmapInSwMode",
                    Collections.singletonList("Landroid/graphics/Bitmap;"), "V")) {
                return new PatchedMethod(m, noOpThrow());
            }
            return m;
        }

        private void collect(Iterable<? extends Method> in, List<Method> out) {
            for (Method m : in) out.add(wrap(m));
        }

        @Override public String getType() { return d.getType(); }
        @Override public int length() { return d.getType().length(); }
        @Override public char charAt(int index) { return d.getType().charAt(index); }
        @Override public CharSequence subSequence(int start, int end) {
            return d.getType().subSequence(start, end);
        }
        @Override public String toString() { return d.getType(); }
        @Override public int compareTo(CharSequence other) { return d.getType().compareTo(other.toString()); }
        @Override public void validateReference() throws Reference.InvalidReferenceException {
            d.validateReference();
        }
        @Override public int hashCode() { return d.hashCode(); }
        @Override public boolean equals(Object other) { return d.equals(other); }
        @Override public int getAccessFlags() { return d.getAccessFlags(); }
        @Override public String getSuperclass() { return d.getSuperclass(); }
        @Override public List<String> getInterfaces() { return d.getInterfaces(); }
        @Override public String getSourceFile() { return d.getSourceFile(); }
        @Override public Set<? extends Annotation> getAnnotations() { return d.getAnnotations(); }
        @Override public Iterable<? extends Field> getStaticFields() { return d.getStaticFields(); }
        @Override public Iterable<? extends Field> getInstanceFields() { return d.getInstanceFields(); }
        @Override public Iterable<? extends Field> getFields() { return d.getFields(); }
        @Override public Iterable<? extends Method> getDirectMethods() {
            List<Method> out = new ArrayList<>();
            collect(d.getDirectMethods(), out);
            return out;
        }
        @Override public Iterable<? extends Method> getVirtualMethods() {
            List<Method> out = new ArrayList<>();
            collect(d.getVirtualMethods(), out);
            return out;
        }
        @Override public Iterable<? extends Method> getMethods() {
            List<Method> out = new ArrayList<>();
            collect(d.getMethods(), out);
            return out;
        }
    }

    private static final class PatchedMethod implements Method {
        final Method d;
        final MethodImplementation impl;

        PatchedMethod(Method d, MethodImplementation impl) {
            this.d = d;
            this.impl = impl;
        }

        @Override public String getDefiningClass() { return d.getDefiningClass(); }
        @Override public String getName() { return d.getName(); }
        @Override public List<? extends CharSequence> getParameterTypes() { return d.getParameterTypes(); }
        @Override public List<? extends MethodParameter> getParameters() { return d.getParameters(); }
        @Override public String getReturnType() { return d.getReturnType(); }
        @Override public int getAccessFlags() { return d.getAccessFlags(); }
        @Override public Set<? extends Annotation> getAnnotations() { return d.getAnnotations(); }
        @Override public Set<HiddenApiRestriction> getHiddenApiRestrictions() {
            return d.getHiddenApiRestrictions();
        }
        @Override public MethodImplementation getImplementation() { return impl; }
        @Override public void validateReference() throws Reference.InvalidReferenceException {
            d.validateReference();
        }
        @Override public int compareTo(MethodReference other) { return d.compareTo(other); }
        @Override public int hashCode() { return d.hashCode(); }
        @Override public boolean equals(Object other) { return d.equals(other); }
    }

    public static void main(String[] args) throws Exception {
        if (args.length != 3) {
            System.err.println("usage: PatchFramework <in-classes.dex> <helper-classes.dex> <out-classes.dex>");
            System.exit(2);
        }
        Opcodes opcodes = Opcodes.forApi(34);
        DexBackedDexFile dex = new DexBackedDexFile(opcodes, Files.readAllBytes(Paths.get(args[0])));
        DexBackedDexFile helperDex =
                new DexBackedDexFile(opcodes, Files.readAllBytes(Paths.get(args[1])));
        DexPool pool = new DexPool(dex.getOpcodes());
        boolean replacedBaseCanvas = false;
        boolean replacedBitmap = false;
        for (ClassDef cls : dex.getClasses()) {
            if (cls.getType().equals("Landroid/graphics/Bitmap;")) replacedBitmap = true;
            if (cls.getType().equals("Landroid/graphics/BaseCanvas;")) replacedBaseCanvas = true;
            pool.internClass(patchClass(cls));
        }
        if (!replacedBitmap || !replacedBaseCanvas) {
            throw new IllegalStateException("expected classes not in input dex");
        }
        int helperCount = 0;
        for (ClassDef cls : helperDex.getClasses()) {
            if (cls.getType().equals(HELPER)) {
                pool.internClass(cls);
                helperCount++;
            }
        }
        if (helperCount != 1) throw new IllegalStateException("helper class not in helper dex");
        File out = new File(args[2]);
        FileDataStore store = new FileDataStore(out);
        try {
            pool.writeTo(store);
        } finally {
            store.close();
        }
    }
}
