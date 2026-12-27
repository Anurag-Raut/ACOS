package android.graphics;

import java.lang.reflect.Constructor;
import java.lang.reflect.Method;
import java.util.WeakHashMap;

/**
 * Blur edges for {@code android.view.RenderNodeOverlay}. The CPU blur of Skia
 * ignores the {@link Shader.TileMode}: it always works as {@code DECAL}, so the
 * edges of a {@code CLAMP} blur (the default of Compose) become transparent.
 *
 * <p>Here a shader first repeats the content outside its edges, and the blur then
 * reads real colours there. The shader needs the size of the node, which is not
 * known when the app makes the effect. So the six {@link RenderEffect} factories
 * that have an edge mode or an input come here. They return the stock effect and
 * keep its recipe, and {@link #forSize} makes the effect for one node size.
 */
public final class RenderEffectOverlay {
    private static final WeakHashMap<RenderEffect, RenderEffectOverlay> RECIPES =
            new WeakHashMap<>();
    private static final RuntimeShader[] EDGES = new RuntimeShader[4];
    private static final String[] EDGE_POSITION = {
        "clamp(p, float2(0.5), size - 0.5)",
        "mod(p, size)",
        "size - abs(mod(p, 2.0 * size) - size)",
    };
    private static final String CROP = " uniform float2 reach; half4 main(float2 p) {"
            + " if (any(lessThan(p, -reach)) || any(greaterThan(p, size + reach)))"
            + " return half4(0); return content.eval(p); }";

    private final String factory;
    private final Object[] arguments;

    private RenderEffectOverlay(String factory, Object[] arguments) {
        this.factory = factory;
        this.arguments = arguments;
    }

    public static RenderEffect createBlurEffect(float x, float y, Shader.TileMode edge) {
        return createBlurEffect(x, y, null, edge);
    }

    public static RenderEffect createBlurEffect(
            float x, float y, RenderEffect input, Shader.TileMode edge) {
        return make("nativeCreateBlurEffect", x, y, input, edge.ordinal());
    }

    public static RenderEffect createOffsetEffect(float x, float y, RenderEffect input) {
        return make("nativeCreateOffsetEffect", x, y, require(input));
    }

    public static RenderEffect createColorFilterEffect(ColorFilter filter, RenderEffect input) {
        return make("nativeCreateColorFilterEffect",
                call(method(ColorFilter.class, "getNativeInstance"), filter), require(input));
    }

    public static RenderEffect createBlendModeEffect(
            RenderEffect dst, RenderEffect src, BlendMode mode) {
        Object xfermode = call(method(BlendMode.class, "getXfermode"), mode);
        try {
            return make("nativeCreateBlendModeEffect", require(dst), require(src),
                    Xfermode.class.getDeclaredField("porterDuffMode").get(xfermode));
        } catch (ReflectiveOperationException e) {
            throw new IllegalStateException("RenderEffect overlay", e);
        }
    }

    public static RenderEffect createChainEffect(RenderEffect outer, RenderEffect inner) {
        return make("nativeCreateChainEffect", require(outer), require(inner));
    }

    /**
     * The effect that draws {@code effect} on a node of this size, or null when
     * {@code effect} has no blur with edges. {@code clipped}: the node clips its
     * content. If it does not, the blur ends three sigma outside the node.
     */
    public static RenderEffect forSize(RenderEffect effect, int width, int height, boolean clipped) {
        RenderEffectOverlay recipe;
        synchronized (RECIPES) {
            recipe = RECIPES.get(effect);
        }
        if (recipe == null) {
            return null;
        }
        Object[] sized = recipe.arguments.clone();
        for (int i = 0; i < sized.length; i++) {
            if (sized[i] instanceof RenderEffect) {
                RenderEffect input = forSize((RenderEffect) sized[i], width, height, clipped);
                sized[i] = input == null ? sized[i] : input;
            }
        }
        int decal = Shader.TileMode.DECAL.ordinal();
        if (!recipe.hasEdge()) {
            return create(recipe.factory, sized);
        }
        RenderEffect repeated = edgeEffect((Integer) sized[3], width, height, 0, 0);
        sized[2] = sized[2] == null ? repeated
                : create("nativeCreateChainEffect", repeated, sized[2]);
        sized[3] = decal;
        RenderEffect blur = create(recipe.factory, sized);
        return clipped ? blur : create("nativeCreateChainEffect", edgeEffect(
                decal, width, height, blurReach(sized[0]), blurReach(sized[1])), blur);
    }

    private static float blurReach(Object radius) {
        return (float) Math.ceil(3 * (0.57735f * (Float) radius + 0.5f));
    }

    /** The content repeated by one edge mode. {@code DECAL}: nothing beyond the reach. */
    private static RenderEffect edgeEffect(
            int mode, int width, int height, float reachX, float reachY) {
        boolean crop = mode == Shader.TileMode.DECAL.ordinal();
        synchronized (EDGES) {
            if (EDGES[mode] == null) {
                EDGES[mode] = new RuntimeShader("uniform shader content; uniform float2 size;"
                        + (crop ? CROP : " half4 main(float2 p) { return content.eval("
                                + EDGE_POSITION[mode] + "); }"));
            }
            EDGES[mode].setFloatUniform("size", width, height);
            if (crop) {
                EDGES[mode].setFloatUniform("reach", reachX, reachY);
            }
            return RenderEffect.createRuntimeShaderEffect(EDGES[mode], "content");
        }
    }

    private boolean hasEdge() {
        return factory.equals("nativeCreateBlurEffect")
                && (Integer) arguments[3] != Shader.TileMode.DECAL.ordinal();
    }

    private static RenderEffect make(String factory, Object... arguments) {
        RenderEffect effect = create(factory, arguments);
        RenderEffectOverlay recipe = new RenderEffectOverlay(factory, arguments);
        synchronized (RECIPES) {
            boolean keep = recipe.hasEdge();
            for (Object argument : arguments) {
                keep |= argument instanceof RenderEffect && RECIPES.containsKey(argument);
            }
            if (keep) {
                RECIPES.put(effect, recipe);
            }
        }
        return effect;
    }

    private static RenderEffect create(String factory, Object... arguments) {
        Object[] natives = arguments.clone();
        for (int i = 0; i < natives.length; i++) {
            if (natives[i] == null) {
                natives[i] = 0L;
            } else if (natives[i] instanceof RenderEffect) {
                natives[i] = call(method(RenderEffect.class, "getNativeInstance"), natives[i]);
            }
        }
        try {
            for (Method method : RenderEffect.class.getDeclaredMethods()) {
                if (method.getName().equals(factory)) {
                    Constructor<RenderEffect> constructor =
                            RenderEffect.class.getDeclaredConstructor(long.class);
                    constructor.setAccessible(true);
                    return constructor.newInstance(call(method, null, natives));
                }
            }
            throw new NoSuchMethodException(factory);
        } catch (ReflectiveOperationException e) {
            throw new IllegalStateException("RenderEffect overlay", e);
        }
    }

    private static RenderEffect require(RenderEffect input) {
        return java.util.Objects.requireNonNull(input);
    }

    private static Method method(Class<?> owner, String name) {
        try {
            return owner.getDeclaredMethod(name);
        } catch (NoSuchMethodException e) {
            throw new IllegalStateException("RenderEffect overlay", e);
        }
    }

    private static Object call(Method method, Object owner, Object... arguments) {
        try {
            method.setAccessible(true);
            return method.invoke(owner, arguments);
        } catch (ReflectiveOperationException e) {
            throw new IllegalStateException("RenderEffect overlay", e);
        }
    }
}
