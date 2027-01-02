import com.android.tools.smali.dexlib2.HiddenApiRestriction;
import com.android.tools.smali.dexlib2.Opcode;
import com.android.tools.smali.dexlib2.Opcodes;
import com.android.tools.smali.dexlib2.builder.MethodImplementationBuilder;
import com.android.tools.smali.dexlib2.builder.MutableMethodImplementation;
import com.android.tools.smali.dexlib2.builder.BuilderInstruction;
import com.android.tools.smali.dexlib2.builder.Label;
import com.android.tools.smali.dexlib2.builder.instruction.BuilderInstruction10t;
import com.android.tools.smali.dexlib2.builder.instruction.BuilderInstruction10x;
import com.android.tools.smali.dexlib2.builder.instruction.BuilderInstruction11n;
import com.android.tools.smali.dexlib2.builder.instruction.BuilderInstruction11x;
import com.android.tools.smali.dexlib2.builder.instruction.BuilderInstruction22c;
import com.android.tools.smali.dexlib2.builder.instruction.BuilderInstruction22t;
import com.android.tools.smali.dexlib2.builder.instruction.BuilderInstruction35c;
import com.android.tools.smali.dexlib2.builder.instruction.BuilderInstruction3rc;
import com.android.tools.smali.dexlib2.dexbacked.DexBackedDexFile;
import com.android.tools.smali.dexlib2.iface.Annotation;
import com.android.tools.smali.dexlib2.iface.ClassDef;
import com.android.tools.smali.dexlib2.iface.Field;
import com.android.tools.smali.dexlib2.iface.Method;
import com.android.tools.smali.dexlib2.iface.MethodImplementation;
import com.android.tools.smali.dexlib2.iface.MethodParameter;
import com.android.tools.smali.dexlib2.iface.instruction.FiveRegisterInstruction;
import com.android.tools.smali.dexlib2.iface.instruction.Instruction;
import com.android.tools.smali.dexlib2.iface.instruction.NarrowLiteralInstruction;
import com.android.tools.smali.dexlib2.iface.instruction.OneRegisterInstruction;
import com.android.tools.smali.dexlib2.iface.instruction.ReferenceInstruction;
import com.android.tools.smali.dexlib2.iface.instruction.RegisterRangeInstruction;
import com.android.tools.smali.dexlib2.iface.instruction.TwoRegisterInstruction;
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
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;

public final class PatchFramework {
    private static final String HELPER = "Landroid/graphics/HardwareBitmapOverlay;";
    private static final String TEXTURE_HELPER = "Landroid/view/TextureViewOverlay;";
    private static final String TEXTURE_VIEW = "Landroid/view/TextureView;";
    private static final String VIEW_ROOT = "Landroid/view/ViewRootImpl;";
    private static final String SURFACE = "Landroid/view/Surface;";
    private static final String REPLAY_HELPER = "Landroid/view/RenderNodeOverlay;";
    private static final String RENDER_EFFECT = "Landroid/graphics/RenderEffect;";
    private static final String SIZED_EFFECT = "Landroid/graphics/RenderEffectOverlay;";
    private static final String CANVAS = "Landroid/graphics/Canvas;";
    private static final String ANIMATOR_UI =
            "Landroid/graphics/drawable/AnimatedVectorDrawable$VectorDrawableAnimatorUI;";
    private static final String ANIMATOR_HELPER =
            "Landroid/graphics/drawable/AnimatorNextFrame;";
    private static final String EDGE_EFFECT = "Landroid/widget/EdgeEffect;";
    private static final String RENDER_NODE = "Landroid/graphics/RenderNode;";
    private static final String VIEW = "Landroid/view/View;";
    private static final String OBJECT = "Ljava/lang/Object;";
    private static final String BITMAP = "Landroid/graphics/Bitmap;";
    private static final List<String> DRAW_SOFTWARE_PARAMS = Arrays.asList(
            "Landroid/view/Surface;", "Landroid/view/View$AttachInfo;", "I", "I", "Z",
            "Landroid/graphics/Rect;", "Landroid/graphics/Rect;");
    private static final List<String> INVALIDATE_CHILD_IN_PARENT_PARAMS = Arrays.asList(
            "[I", "Landroid/graphics/Rect;");
    private static final ImmutableMethodReference SOFTWARE_COPY = new ImmutableMethodReference(
            HELPER, "softwareCopy",
            Arrays.asList("Landroid/graphics/Bitmap;"), "Landroid/graphics/Bitmap;");
    private static final ImmutableMethodReference ON_RECYCLE = new ImmutableMethodReference(
            HELPER, "onRecycle", Arrays.asList("Landroid/graphics/Bitmap;"), "V");
    private static final ImmutableMethodReference ENABLE_HW_IN_SW_MODE =
            new ImmutableMethodReference("Landroid/graphics/Canvas;", "setHwFeaturesInSwModeEnabled",
                    Collections.singletonList("Z"), "V");

    private static ImmutableMethodReference textureHelper(String name, String... params) {
        return new ImmutableMethodReference(TEXTURE_HELPER, name, Arrays.asList(params), "V");
    }

    private static ImmutableMethodReference replayHelper(String name, String ret, String... params) {
        return new ImmutableMethodReference(REPLAY_HELPER, name, Arrays.asList(params), ret);
    }

    private static MethodReference calledMethod(Instruction ins) {
        if (!(ins instanceof ReferenceInstruction)) return null;
        Reference ref = ((ReferenceInstruction) ins).getReference();
        return ref instanceof MethodReference ? (MethodReference) ref : null;
    }

    /**
     * Call {@code TextureViewOverlay.draw(this, canvas)} just before the stock
     * {@code canvas.isHardwareAccelerated()} test, after the view cleared its
     * dirty flags, so that an {@code invalidate()} from a listener is kept.
     */
    private static MethodImplementation drawTextureInSoftware(MethodImplementation original) {
        MutableMethodImplementation impl = new MutableMethodImplementation(original);
        int canvas = impl.getRegisterCount() - 1;
        List<? extends Instruction> instructions = impl.getInstructions();
        for (int i = 0; i < instructions.size(); i++) {
            MethodReference called = calledMethod(instructions.get(i));
            if (called != null && called.getName().equals("isHardwareAccelerated")) {
                impl.addInstruction(i, new BuilderInstruction35c(Opcode.INVOKE_STATIC, 2,
                        canvas - 1, canvas, 0, 0, 0,
                        textureHelper("draw", TEXTURE_VIEW, "Landroid/graphics/Canvas;")));
                return impl;
            }
        }
        throw new IllegalStateException("TextureView.draw isHardwareAccelerated not found");
    }

    private static MethodImplementation prependCall(
            MethodImplementation original, int args, ImmutableMethodReference target) {
        MutableMethodImplementation impl = new MutableMethodImplementation(original);
        int first = impl.getRegisterCount() - args;
        impl.addInstruction(0, new BuilderInstruction35c(Opcode.INVOKE_STATIC, args,
                first, args > 1 ? first + 1 : 0, 0, 0, 0, target));
        return impl;
    }

    /**
     * {@code invalidateParentIfNeeded()} does nothing in a software window, so a
     * new transform or a new texture would not be drawn. Call {@code invalidate()}.
     */
    private static MethodImplementation invalidateSelf(MethodImplementation original) {
        MutableMethodImplementation impl = new MutableMethodImplementation(original);
        List<? extends Instruction> instructions = impl.getInstructions();
        for (int i = 0; i < instructions.size(); i++) {
            MethodReference called = calledMethod(instructions.get(i));
            if (called != null && called.getName().equals("invalidateParentIfNeeded")) {
                int view = ((FiveRegisterInstruction) instructions.get(i)).getRegisterC();
                impl.replaceInstruction(i, new BuilderInstruction35c(Opcode.INVOKE_VIRTUAL, 1,
                        view, 0, 0, 0, 0, new ImmutableMethodReference(TEXTURE_VIEW, "invalidate",
                                Collections.<String>emptyList(), "V")));
                return impl;
            }
        }
        throw new IllegalStateException("TextureView invalidateParentIfNeeded not found");
    }

    /**
     * Raydo draws into software window surfaces, so there is no hwui context to
     * render into. Delegate to {@code lockCanvas(null)} so a hardware canvas
     * request gets a real software canvas on this surface.
     */
    private static MethodImplementation lockHardwareInSoftware() {
        MethodImplementationBuilder b = new MethodImplementationBuilder(2);
        b.addInstruction(new BuilderInstruction11n(Opcode.CONST_4, 0, 0));
        b.addInstruction(new BuilderInstruction35c(Opcode.INVOKE_VIRTUAL, 2, 1, 0, 0, 0, 0,
                new ImmutableMethodReference(SURFACE, "lockCanvas",
                        Collections.singletonList("Landroid/graphics/Rect;"),
                        "Landroid/graphics/Canvas;")));
        b.addInstruction(new BuilderInstruction11x(Opcode.MOVE_RESULT_OBJECT, 0));
        b.addInstruction(new BuilderInstruction11x(Opcode.RETURN_OBJECT, 0));
        return b.getMethodImplementation();
    }

    /** The patched body of a {@code TextureView} method, or null for the others. */
    private static MethodImplementation patchTextureView(Method m) {
        List<String> none = Collections.emptyList();
        MethodImplementation body = m.getImplementation();
        if (matches(m, "draw", Arrays.asList("Landroid/graphics/Canvas;"), "V")) {
            return drawTextureInSoftware(body);
        }
        if (matches(m, "getBitmap", Arrays.asList(BITMAP), BITMAP)) {
            return prependCall(body, 2, textureHelper("copyInto", TEXTURE_VIEW, BITMAP));
        }
        if (matches(m, "getLayerType", none, "I")) {
            MethodImplementationBuilder b = new MethodImplementationBuilder(2);
            b.addInstruction(new BuilderInstruction35c(Opcode.INVOKE_STATIC, 1, 1, 0, 0, 0, 0,
                    new ImmutableMethodReference(TEXTURE_HELPER, "layerType",
                            Collections.singletonList(TEXTURE_VIEW), "I")));
            b.addInstruction(new BuilderInstruction11x(Opcode.MOVE_RESULT, 0));
            b.addInstruction(new BuilderInstruction11x(Opcode.RETURN, 0));
            return b.getMethodImplementation();
        }
        if (matches(m, "destroyHardwareLayer", none, "V")) {
            return prependCall(body, 1, textureHelper("destroy", TEXTURE_VIEW));
        }
        if (matches(m, "setTransform", Arrays.asList("Landroid/graphics/Matrix;"), "V")
                || matches(m, "setSurfaceTexture",
                        Arrays.asList("Landroid/graphics/SurfaceTexture;"), "V")) {
            return invalidateSelf(body);
        }
        return null;
    }

    /**
     * The classes with a window replay patch: {name for the log, patched methods}.
     * {@link #patchReplay} has the patches.
     */
    private static final Map<String, Object[]> REPLAY_CLASSES = new HashMap<>();
    static {
        REPLAY_CLASSES.put(CANVAS, new Object[] {"canvas", 1});
        REPLAY_CLASSES.put(EDGE_EFFECT, new Object[] {"edgeeffect", 1});
        REPLAY_CLASSES.put(RENDER_NODE, new Object[] {"rendernode", 3});
        REPLAY_CLASSES.put(RENDER_EFFECT, new Object[] {"rendereffect", 6});
        REPLAY_CLASSES.put(VIEW, new Object[] {"view", 3});
        REPLAY_CLASSES.put(VIEW_ROOT, new Object[] {"viewroot", 2});
        REPLAY_CLASSES.put(TEXTURE_VIEW, new Object[] {"textureview", 1});
        REPLAY_CLASSES.put("Landroid/view/SurfaceView;", new Object[] {"surfaceview", 1});
        REPLAY_CLASSES.put("Landroid/view/ViewRootInsetsControllerHost;",
                new Object[] {"insets", 2});
        REPLAY_CLASSES.put("Landroid/graphics/drawable/AnimatedVectorDrawable;",
                new Object[] {"animatedvector", 1});
        REPLAY_CLASSES.put(
                "Landroid/graphics/drawable/AnimatedVectorDrawable$VectorDrawableAnimatorRT;",
                new Object[] {"animatedvector-rt", 1});
        REPLAY_CLASSES.put(ANIMATOR_UI, new Object[] {"animatedvector-ui", 1});
    }

    /** The patch of {@code m} for {@code RenderNodeOverlay}, on top of {@code body}, or null. */
    private static MethodImplementation patchReplay(String cls, Method m, MethodImplementation body) {
        String name = m.getName();
        if (cls.equals(CANVAS)) {
            if (!matches(m, "drawRenderNode", Arrays.asList(RENDER_NODE), "V")) return null;
            MethodImplementationBuilder b = new MethodImplementationBuilder(2);
            b.addInstruction(new BuilderInstruction35c(Opcode.INVOKE_STATIC, 2, 0, 1, 0, 0, 0,
                    replayHelper("drawRenderNode", "V", CANVAS, RENDER_NODE)));
            b.addInstruction(new BuilderInstruction10x(Opcode.RETURN_VOID));
            return b.getMethodImplementation();
        }
        if (cls.equals(ANIMATOR_UI)) {
            return matches(m, "onDraw", Arrays.asList(CANVAS), "V") ? animateOnNextFrame() : null;
        }
        if (cls.equals(EDGE_EFFECT)) {
            return matches(m, "draw", Arrays.asList(CANVAS), "Z") ? keepStretch(body) : null;
        }
        if (cls.equals(RENDER_NODE)) {
            if (name.equals("setRenderEffect")) {
                return prependCall(body, 2,
                        replayHelper("onRenderEffect", "V", RENDER_NODE, OBJECT));
            }
            if (name.equals("setElevation")) {
                return prependCall(body, 2, replayHelper("onElevation", "V", RENDER_NODE, "F"));
            }
            if (name.equals("addPositionUpdateListener")) {
                return prependCall(body, 2,
                        replayHelper("onPositionListener", "V", RENDER_NODE, OBJECT));
            }
            return null;
        }
        if (cls.equals(RENDER_EFFECT)) {
            boolean hasEdge = name.equals("createBlurEffect");
            boolean hasInput = name.startsWith("create")
                    && m.getParameterTypes().stream().anyMatch(RENDER_EFFECT::contentEquals);
            return hasEdge || hasInput ? callHelperInstead(m, SIZED_EFFECT) : null;
        }
        if (cls.equals(VIEW_ROOT)) {
            if (name.equals("destroyHardwareRenderer")) {
                return prependCall(body, 1, replayHelper("closeWindow", "V", OBJECT));
            }
            return matches(m, "drawSoftware", DRAW_SOFTWARE_PARAMS, "Z")
                    ? drawWindowWithHelper(body) : null;
        }
        if (cls.equals(VIEW)) {
            if (matches(m, "canHaveDisplayList", Collections.<String>emptyList(), "Z")) {
                MethodImplementationBuilder b = new MethodImplementationBuilder(2);
                b.addInstruction(new BuilderInstruction35c(Opcode.INVOKE_STATIC, 1, 1, 0, 0, 0, 0,
                        replayHelper("canHaveDisplayList", "Z", VIEW)));
                b.addInstruction(new BuilderInstruction11x(Opcode.MOVE_RESULT, 0));
                b.addInstruction(new BuilderInstruction11x(Opcode.RETURN, 0));
                return b.getMethodImplementation();
            }
            return name.equals("startDragAndDrop") || name.equals("updateDragShadow")
                    ? withoutRenderThread(body) : null;
        }
        if (cls.equals(TEXTURE_VIEW) && !name.equals("draw")) return null;
        return withoutRenderThread(body);
    }

    /**
     * The stock {@code draw} ends a stretch on a canvas that cannot show it, so
     * {@code getDistance()} is 0 in a software window and a scroll view does not
     * react to the pull. Keep the state and run the release animation instead.
     */
    private static MethodImplementation keepStretch(MethodImplementation original) {
        final int typeStretch = 1;
        final int stateRecede = 3;
        MutableMethodImplementation impl = new MutableMethodImplementation(original);
        List<? extends Instruction> code = impl.getInstructions();
        int behavior = -1;
        for (int i = 0; i + 2 < code.size(); i++) {
            MethodReference called = calledMethod(code.get(i));
            if (called != null && called.getName().equals("getCurrentEdgeEffectBehavior")) {
                behavior = ((OneRegisterInstruction) code.get(i + 1)).getRegisterA();
            }
            if (behavior < 0 || !writes(code.get(i), "mState")
                    || !writes(code.get(i + 1), "mDistance")
                        && !writes(code.get(i + 2), "mDistance")) {
                continue;
            }
            int end = i;
            while (!writes(code.get(end), "mVelocity")) end++;
            int self = ((TwoRegisterInstruction) code.get(i)).getRegisterB();
            Label reset = impl.newLabelForIndex(i);
            Label done = impl.newLabelForIndex(end + 1);
            int value = 8;
            int expected = 9;
            List<BuilderInstruction> added = Arrays.asList(
                    new BuilderInstruction11n(Opcode.CONST_4, expected, typeStretch),
                    new BuilderInstruction22t(Opcode.IF_NE, behavior, expected, reset),
                    new BuilderInstruction22c(Opcode.IGET, value, self,
                            new ImmutableFieldReference(EDGE_EFFECT, "mState", "I")),
                    new BuilderInstruction11n(Opcode.CONST_4, expected, stateRecede),
                    new BuilderInstruction22t(Opcode.IF_NE, value, expected, done),
                    new BuilderInstruction35c(Opcode.INVOKE_DIRECT, 1, self, 0, 0, 0, 0,
                            new ImmutableMethodReference(EDGE_EFFECT, "updateSpring",
                                    Collections.<String>emptyList(), "V")),
                    new BuilderInstruction10t(Opcode.GOTO, done));
            for (int k = 0; k < added.size(); k++) impl.addInstruction(i + k, added.get(k));
            return impl;
        }
        throw new IllegalStateException("EdgeEffect.draw reset not found");
    }

    /**
     * The stock body invalidates the view while it draws. In a software window the
     * main thread then never gets idle, and {@code waitForIdleSync()} hangs.
     */
    private static MethodImplementation animateOnNextFrame() {
        String set = "Landroid/animation/AnimatorSet;";
        String drawable = "Landroid/graphics/drawable/Drawable;";
        MethodImplementationBuilder b = new MethodImplementationBuilder(4);
        b.addInstruction(new BuilderInstruction22c(Opcode.IGET_OBJECT, 0, 2,
                new ImmutableFieldReference(ANIMATOR_UI, "mSet", set)));
        b.addInstruction(new BuilderInstruction22c(Opcode.IGET_OBJECT, 1, 2,
                new ImmutableFieldReference(ANIMATOR_UI, "mDrawable", drawable)));
        b.addInstruction(new BuilderInstruction35c(Opcode.INVOKE_STATIC, 2, 0, 1, 0, 0, 0,
                new ImmutableMethodReference(ANIMATOR_HELPER, "onDraw",
                        Arrays.asList(set, drawable), "V")));
        b.addInstruction(new BuilderInstruction10x(Opcode.RETURN_VOID));
        return b.getMethodImplementation();
    }

    private static boolean writes(Instruction ins, String field) {
        return ins.getOpcode() == Opcode.IPUT
                && ((FieldReference) ((ReferenceInstruction) ins).getReference())
                        .getName().equals(field);
    }

    /** A body that gives the arguments of the static {@code m} to its namesake in {@code helper}. */
    private static MethodImplementation callHelperInstead(Method m, String helper) {
        int count = m.getParameterTypes().size();
        MethodImplementationBuilder b = new MethodImplementationBuilder(count);
        b.addInstruction(new BuilderInstruction3rc(Opcode.INVOKE_STATIC_RANGE, 0, count,
                new ImmutableMethodReference(
                        helper, m.getName(), m.getParameterTypes(), m.getReturnType())));
        b.addInstruction(new BuilderInstruction11x(Opcode.MOVE_RESULT_OBJECT, 0));
        b.addInstruction(new BuilderInstruction11x(Opcode.RETURN_OBJECT, 0));
        return b.getMethodImplementation();
    }

    /**
     * Replace {@code mView.draw(canvas)} in {@code drawSoftware} and invoke
     * {@code RenderNodeOverlay.onSoftwareFrameCommitted(attachInfo)} right after
     * {@code surface.unlockCanvasAndPost(canvas)} succeeds.
     */
    private static MethodImplementation drawWindowWithHelper(MethodImplementation original) {
        MutableMethodImplementation impl = new MutableMethodImplementation(original);
        boolean patchedDraw = false;
        boolean patchedCommit = false;
        int attachInfoReg = impl.getRegisterCount() - 6;
        List<? extends Instruction> instructions = impl.getInstructions();
        for (int i = instructions.size() - 1; i >= 0; i--) {
            MethodReference called = calledMethod(instructions.get(i));
            if (called == null) continue;
            if (called.getDefiningClass().equals(SURFACE)
                    && called.getName().equals("unlockCanvasAndPost")) {
                impl.addInstruction(i + 1, new BuilderInstruction3rc(
                        Opcode.INVOKE_STATIC_RANGE, attachInfoReg, 1,
                        replayHelper("onSoftwareFrameCommitted", "V", OBJECT)));
                patchedCommit = true;
            } else if (!patchedDraw && called.getDefiningClass().equals(VIEW)
                    && called.getName().equals("draw")) {
                FiveRegisterInstruction call = (FiveRegisterInstruction) instructions.get(i);
                impl.replaceInstruction(i, new BuilderInstruction35c(Opcode.INVOKE_STATIC, 2,
                        call.getRegisterC(), call.getRegisterD(), 0, 0, 0,
                        replayHelper("drawWindow", "V", VIEW, CANVAS)));
                patchedDraw = true;
            }
        }
        if (!patchedDraw) {
            throw new IllegalStateException("drawSoftware View.draw not found");
        }
        if (!patchedCommit) {
            throw new IllegalStateException("drawSoftware unlockCanvasAndPost not found");
        }
        return impl;
    }

    /** Ask the helper instead of {@code isHardwareAccelerated()}; null without such a call. */
    private static MethodImplementation withoutRenderThread(MethodImplementation original) {
        if (original == null) return null;
        MutableMethodImplementation impl = new MutableMethodImplementation(original);
        List<? extends Instruction> instructions = impl.getInstructions();
        ImmutableMethodReference target = replayHelper("hasRenderThread", "Z", OBJECT);
        boolean found = false;
        for (int i = 0; i < instructions.size(); i++) {
            Instruction ins = instructions.get(i);
            MethodReference called = calledMethod(ins);
            if (called == null || !called.getName().equals("isHardwareAccelerated")) continue;
            impl.replaceInstruction(i, ins instanceof RegisterRangeInstruction
                    ? new BuilderInstruction3rc(Opcode.INVOKE_STATIC_RANGE,
                            ((RegisterRangeInstruction) ins).getStartRegister(), 1, target)
                    : new BuilderInstruction35c(Opcode.INVOKE_STATIC, 1,
                            ((FiveRegisterInstruction) ins).getRegisterC(), 0, 0, 0, 0, target));
            found = true;
        }
        return found ? impl : null;
    }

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

    private static MethodImplementation enableHwInDrawSoftware(MethodImplementation original) {
        MutableMethodImplementation impl = new MutableMethodImplementation(original);
        List<? extends Instruction> instructions = impl.getInstructions();
        for (int i = 0; i < instructions.size(); i++) {
            Instruction ins = instructions.get(i);
            if (ins.getOpcode() != Opcode.INVOKE_VIRTUAL) continue;
            Reference ref = ((ReferenceInstruction) ins).getReference();
            if (!(ref instanceof MethodReference)) continue;
            MethodReference mr = (MethodReference) ref;
            if (mr.getDefiningClass().equals("Landroid/graphics/Canvas;")
                    && mr.getName().equals("setDensity")) {
                int canvas = ((FiveRegisterInstruction) ins).getRegisterC();
                int enabled = constTrueRegister(instructions, i);
                impl.addInstruction(i + 1, new BuilderInstruction35c(
                        Opcode.INVOKE_VIRTUAL, 2, canvas, enabled, 0, 0, 0, ENABLE_HW_IN_SW_MODE));
                return impl;
            }
        }
        throw new IllegalStateException("drawSoftware setDensity not found");
    }

    /**
     * Drop {@code checkThread()} in {@code ViewRootImpl.invalidateChildInParent}
     * so software-window {@code View.invalidate()} matches the hardware path
     * ({@code onDescendantInvalidated}, which has no thread check on API 34).
     */
    private static MethodImplementation stripCheckThread(MethodImplementation original) {
        MutableMethodImplementation impl = new MutableMethodImplementation(original);
        List<? extends Instruction> instructions = impl.getInstructions();
        for (int i = 0; i < instructions.size(); i++) {
            MethodReference called = calledMethod(instructions.get(i));
            if (called != null && called.getDefiningClass().equals(VIEW_ROOT)
                    && called.getName().equals("checkThread")
                    && called.getParameterTypes().isEmpty()) {
                impl.replaceInstruction(i, new BuilderInstruction10x(Opcode.NOP));
                return impl;
            }
        }
        throw new IllegalStateException("invalidateChildInParent checkThread not found");
    }

    /**
     * The register that holds the literal 1 at instruction {@code end}: set by a
     * {@code const/4 vN, 1} in the straight-line prefix of {@code drawSoftware}
     * and not written again before {@code end}. Fails closed when the prefix has
     * a branch or no such register, so a different framework build is refused
     * rather than patched with a guessed register.
     */
    private static int constTrueRegister(List<? extends Instruction> instructions, int end) {
        Map<Integer, Boolean> isTrue = new HashMap<>();
        for (int i = 0; i < end; i++) {
            Instruction ins = instructions.get(i);
            Opcode op = ins.getOpcode();
            String name = op.name();
            if (!op.canContinue() || name.startsWith("IF_") || name.startsWith("GOTO")
                    || name.endsWith("_SWITCH")) {
                throw new IllegalStateException("drawSoftware prefix is not straight-line at " + i);
            }
            if (op.setsRegister() && ins instanceof OneRegisterInstruction) {
                int reg = ((OneRegisterInstruction) ins).getRegisterA();
                boolean one = op == Opcode.CONST_4 && ins instanceof NarrowLiteralInstruction
                        && ((NarrowLiteralInstruction) ins).getNarrowLiteral() == 1;
                isTrue.put(reg, one);
                if (op.setsWideRegister()) isTrue.put(reg + 1, false);
            }
        }
        for (Map.Entry<Integer, Boolean> e : isTrue.entrySet()) {
            if (e.getValue()) return e.getKey();
        }
        throw new IllegalStateException("drawSoftware has no const/4 1 register before setDensity");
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
        if (cls.getType().equals(BITMAP)) {
            boolean nativeInstance = false;
            boolean recycle = false;
            for (Method m : cls.getMethods()) {
                if (matches(m, "getNativeInstance", Collections.emptyList(), "J")) nativeInstance = true;
                if (matches(m, "recycle", Collections.emptyList(), "V")) recycle = true;
            }
            if (!nativeInstance || !recycle) {
                throw new IllegalStateException("target method missing in " + cls.getType());
            }
            return new PatchedClass(cls, "bitmap");
        }
        if (cls.getType().equals(VIEW_ROOT)) {
            boolean drawSoftware = false;
            boolean invalidateChildInParent = false;
            for (Method m : cls.getMethods()) {
                if (matches(m, "drawSoftware", DRAW_SOFTWARE_PARAMS, "Z")) drawSoftware = true;
                if (matches(m, "invalidateChildInParent",
                        INVALIDATE_CHILD_IN_PARENT_PARAMS, "Landroid/view/ViewParent;")) {
                    invalidateChildInParent = true;
                }
            }
            if (!drawSoftware || !invalidateChildInParent) {
                throw new IllegalStateException("target method missing in " + cls.getType());
            }
            return new PatchedClass(cls, "viewroot");
        }
        if (cls.getType().equals(SURFACE)) {
            boolean lockHardware = false;
            for (Method m : cls.getMethods()) {
                if (matches(m, "lockHardwareCanvas", Collections.emptyList(),
                        "Landroid/graphics/Canvas;")) lockHardware = true;
            }
            if (!lockHardware) {
                throw new IllegalStateException("target method missing in " + cls.getType());
            }
            return new PatchedClass(cls, "surface");
        }
        if (cls.getType().equals(TEXTURE_VIEW)) {
            int patched = 0;
            for (Method m : cls.getMethods()) {
                if (patchTextureView(m) != null) patched++;
            }
            if (patched != 6) {
                throw new IllegalStateException("target method missing in " + cls.getType());
            }
            return new PatchedClass(cls, "textureview");
        }
        return REPLAY_CLASSES.containsKey(cls.getType())
                ? new PatchedClass(cls, (String) REPLAY_CLASSES.get(cls.getType())[0]) : cls;
    }

    private static final class PatchedClass implements ClassDef {
        final ClassDef d;
        final String kind;

        PatchedClass(ClassDef d, String kind) {
            this.d = d;
            this.kind = kind;
            Object[] replay = REPLAY_CLASSES.get(d.getType());
            if (replay == null) return;
            int patched = 0;
            for (Method m : d.getMethods()) {
                if (patchReplay(d.getType(), m, m.getImplementation()) != null) patched++;
            }
            if (patched != (Integer) replay[1]) {
                throw new IllegalStateException(
                        d.getType() + ": " + patched + " replay methods, not " + replay[1]);
            }
        }

        private Method wrap(Method m) {
            Method base = wrapBase(m);
            if (!REPLAY_CLASSES.containsKey(d.getType())) return base;
            MethodImplementation impl = patchReplay(d.getType(), m, base.getImplementation());
            return impl == null ? base : new PatchedMethod(m, impl);
        }

        private Method wrapBase(Method m) {
            if (kind.equals("bitmap") && matches(m, "getNativeInstance", Collections.emptyList(), "J")) {
                return new PatchedMethod(m, replaceGetNativeInstance());
            }
            if (kind.equals("bitmap") && matches(m, "recycle", Collections.emptyList(), "V")) {
                MethodImplementation orig = m.getImplementation();
                if (orig == null) throw new IllegalStateException("recycle has no code");
                return new PatchedMethod(m, prependRecycle(orig));
            }
            if (kind.equals("viewroot") && matches(m, "drawSoftware", DRAW_SOFTWARE_PARAMS, "Z")) {
                MethodImplementation orig = m.getImplementation();
                if (orig == null) throw new IllegalStateException("drawSoftware has no code");
                return new PatchedMethod(m, enableHwInDrawSoftware(orig));
            }
            if (kind.equals("viewroot") && matches(m, "invalidateChildInParent",
                    INVALIDATE_CHILD_IN_PARENT_PARAMS, "Landroid/view/ViewParent;")) {
                MethodImplementation orig = m.getImplementation();
                if (orig == null) {
                    throw new IllegalStateException("invalidateChildInParent has no code");
                }
                return new PatchedMethod(m, stripCheckThread(orig));
            }
            if (kind.equals("surface") && matches(m, "lockHardwareCanvas",
                    Collections.emptyList(), "Landroid/graphics/Canvas;")) {
                return new PatchedMethod(m, lockHardwareInSoftware());
            }
            if (kind.equals("textureview")) {
                MethodImplementation impl = patchTextureView(m);
                if (impl != null) return new PatchedMethod(m, impl);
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

    private static void internHelper(DexPool pool, DexBackedDexFile helperDex, String type) {
        for (ClassDef cls : helperDex.getClasses()) {
            if (cls.getType().equals(type)) {
                pool.internClass(cls);
                return;
            }
        }
        throw new IllegalStateException("helper class not in helper dex: " + type);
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
        List<String> patched = new ArrayList<>();
        for (ClassDef cls : dex.getClasses()) {
            ClassDef result = patchClass(cls);
            if (result instanceof PatchedClass) patched.add(((PatchedClass) result).kind);
            pool.internClass(result);
        }
        if (patched.contains("bitmap")) internHelper(pool, helperDex, HELPER);
        if (patched.contains("textureview")) internHelper(pool, helperDex, TEXTURE_HELPER);
        if (patched.contains("view")) internHelper(pool, helperDex, REPLAY_HELPER);
        if (patched.contains("animatedvector-ui")) internHelper(pool, helperDex, ANIMATOR_HELPER);
        if (patched.contains("rendereffect")) internHelper(pool, helperDex, SIZED_EFFECT);
        if (patched.isEmpty()) {
            System.out.println("unchanged");
            return;
        }
        for (String kind : patched) System.out.println("patched:" + kind);
        File out = new File(args[2]);
        FileDataStore store = new FileDataStore(out);
        try {
            pool.writeTo(store);
        } finally {
            store.close();
        }
    }
}
