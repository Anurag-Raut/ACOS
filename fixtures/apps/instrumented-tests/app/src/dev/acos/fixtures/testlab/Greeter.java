package dev.acos.fixtures.testlab;

/** The logic that the plain JUnit test covers. */
public final class Greeter {
    private Greeter() {}

    public static String greet(String name) {
        String trimmed = name.trim();
        return trimmed.isEmpty() ? "Hello, nobody" : "Hello, " + trimmed;
    }
}
