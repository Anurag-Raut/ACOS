package dev.acos.fixtures.testlab;

/** The logic that the plain JUnit test covers. */
public final class Greeter {
    static {
        System.loadLibrary("testlab");
    }

    private Greeter() {}

    static native String nativeArch();

    public static String greet(String name) {
        if (nativeArch().isEmpty()) {
            throw new IllegalStateException("empty native arch");
        }
        String trimmed = name.trim();
        return trimmed.isEmpty() ? "Hello, nobody" : "Hello, " + trimmed;
    }
}
