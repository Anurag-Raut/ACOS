package dev.acos.fixtures.hotreload;

/** The class that the `body` and `members` builds change. */
final class Greeter {
    private final String name;

    Greeter(String name) {
        this.name = name;
    }

    String greeting() {
        return "Hello two, " + name;
    }
}
