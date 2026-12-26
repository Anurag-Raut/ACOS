package dev.acos.fixtures.hotreload;

/** Has a method and a static field more than the base build. */
final class Greeter {
    static int sCalls;

    private final String name;

    Greeter(String name) {
        this.name = name;
    }

    String greeting() {
        return decorate("Hello three, " + name);
    }

    private String decorate(String text) {
        sCalls++;
        return new Decorator().decorate(text) + " call " + sCalls;
    }
}
