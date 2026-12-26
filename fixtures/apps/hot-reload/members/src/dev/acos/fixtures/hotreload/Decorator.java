package dev.acos.fixtures.hotreload;

/** A class that the base build does not have. */
final class Decorator {
    String decorate(String text) {
        return "[" + text + "]";
    }
}
