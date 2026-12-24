import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicIntegerArray;
import java.util.concurrent.atomic.AtomicLongArray;

public class VarHandleGc {
    public static void main(String[] args) throws Exception {
        AtomicLongArray[] longs = new AtomicLongArray[100_000];
        AtomicIntegerArray[] ints = new AtomicIntegerArray[longs.length];
        for (int i = 0; i < longs.length; i++) {
            longs[i] = new AtomicLongArray(1);
            ints[i] = new AtomicIntegerArray(1);
        }
        AtomicBoolean done = new AtomicBoolean();
        Thread gc = new Thread(() -> {
            for (int i = 0; i < 20; i++) System.gc();
            done.set(true);
        });
        gc.start();
        long round = 0;
        while (!done.get()) {
            round++;
            for (int i = 0; i < longs.length; i++) {
                longs[i].lazySet(0, round);
                longs[i].getAndAdd(0, 1);
                longs[i].compareAndSet(0, round + 1, round + 2);
                ints[i].set(0, (int) round);
                ints[i].getAndSet(0, (int) round + 1);
                ints[i].incrementAndGet(0);
                if (longs[i].get(0) != round + 2 || ints[i].get(0) != round + 2) {
                    throw new AssertionError("wrong value at " + i);
                }
            }
        }
        gc.join();
        System.out.println(round > 0 ? "ok" : "no rounds");
    }
}
