// Development-time helper for `cargo xtask noise-probe`: samples the official noises and named
// density functions of one seed at fixed points, so that Vanadite's own implementation can be
// checked value by value. It runs against the official server jar, starts no server, writes no
// world and is never shipped. Values are written as raw float bits.

import java.io.FileWriter;
import java.util.ArrayList;
import java.util.List;

import net.minecraft.SharedConstants;
import net.minecraft.core.Holder;
import net.minecraft.core.HolderLookup;
import net.minecraft.core.registries.Registries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.LevelHeightAccessor;
import net.minecraft.world.level.biome.MultiNoiseBiomeSource;
import net.minecraft.world.level.biome.MultiNoiseBiomeSourceParameterLists;
import net.minecraft.world.level.levelgen.NoiseBasedChunkGenerator;
import net.minecraft.world.level.levelgen.NoiseGeneratorSettings;
import net.minecraft.world.level.levelgen.RandomState;
import net.minecraft.world.level.levelgen.densityfunction.DensityFunction;
import net.minecraft.world.level.levelgen.synth.NormalNoise;
import net.minecraft.world.level.levelgen.NoiseColumn;
import net.minecraft.world.level.levelgen.densityfunction.SamplerContext;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;

public class NoiseProbe {
    static long state = 0x2545F4914F6CDD1DL;

    static long next() {
        state ^= state << 13;
        state ^= state >>> 7;
        state ^= state << 17;
        return state;
    }

    static int range(int min, int max) {
        return min + (int) Math.floorMod(next(), (long) (max - min + 1));
    }

    public static void main(String[] args) throws Exception {
        long seed = Long.parseLong(args[0]);
        int count = Integer.parseInt(args[1]);
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        HolderLookup.Provider lookup = VanillaRegistries.createWorldLookup();
        Holder<NoiseGeneratorSettings> settings =
            lookup.lookupOrThrow(Registries.NOISE_SETTINGS).getOrThrow(NoiseGeneratorSettings.OVERWORLD);
        MultiNoiseBiomeSource biomes = MultiNoiseBiomeSource.createFromPreset(
            lookup.lookupOrThrow(Registries.MULTI_NOISE_BIOME_SOURCE_PARAMETER_LIST)
                .getOrThrow(MultiNoiseBiomeSourceParameterLists.OVERWORLD));
        NoiseBasedChunkGenerator generator = new NoiseBasedChunkGenerator(biomes, settings);
        LevelHeightAccessor height = LevelHeightAccessor.create(-64, 384);
        RandomState random =
            RandomState.createForGenerator(lookup.lookupOrThrow(Registries.NOISE), seed, generator, height);

        // Noise sample points: fractional coordinates, small and large.
        List<double[]> noisePoints = new ArrayList<>();
        for (int i = 0; i < count; i++) {
            double scale = i % 3 == 0 ? 0.01 : i % 3 == 1 ? 1.0 : 200.0;
            noisePoints.add(new double[] {
                range(-100000, 100000) * scale / 7.0,
                range(-1000, 1000) * scale / 13.0,
                range(-100000, 100000) * scale / 11.0});
        }
        // Block positions for density functions: near spawn and far away.
        List<int[]> blockPoints = new ArrayList<>();
        for (int i = 0; i < count; i++) {
            int spread = i % 2 == 0 ? 600 : 29000;
            blockPoints.add(new int[] {range(-spread, spread), range(-64, 319), range(-spread, spread)});
        }

        StringBuilder out = new StringBuilder("{\"seed\":" + seed + ",\"noise_points\":[");
        for (int i = 0; i < noisePoints.size(); i++) {
            double[] p = noisePoints.get(i);
            out.append(i == 0 ? "" : ",").append('[').append(p[0]).append(',').append(p[1]).append(',')
                .append(p[2]).append(']');
        }
        out.append("],\"block_points\":[");
        for (int i = 0; i < blockPoints.size(); i++) {
            int[] p = blockPoints.get(i);
            out.append(i == 0 ? "" : ",").append('[').append(p[0]).append(',').append(p[1]).append(',')
                .append(p[2]).append(']');
        }
        out.append("],\"noises\":{");
        boolean first = true;
        for (Holder.Reference<NormalNoise> noise :
                (Iterable<Holder.Reference<NormalNoise>>) lookup.lookupOrThrow(Registries.NOISE).listElements()::iterator) {
            ResourceKey<NormalNoise> key = noise.key();
            var sampler = random.getOrCreateNoise(key);
            out.append(first ? "" : ",").append('"').append(key.identifier()).append("\":{\"max\":")
                .append(Float.floatToRawIntBits((float) sampler.range().max())).append(",\"values\":[");
            first = false;
            for (int i = 0; i < noisePoints.size(); i++) {
                double[] p = noisePoints.get(i);
                out.append(i == 0 ? "" : ",").append(Float.floatToRawIntBits(sampler.get(p[0], p[1], p[2])));
            }
            out.append("]}");
        }
        out.append("},\"functions\":{");
        first = true;
        for (Holder.Reference<DensityFunction> function :
                (Iterable<Holder.Reference<DensityFunction>>) lookup.lookupOrThrow(Registries.DENSITY_FUNCTION).listElements()::iterator) {
            String name = function.key().identifier().toString();
            if (!name.startsWith("minecraft:overworld/") && name.contains("/")) {
                continue;
            }
            out.append(first ? "" : ",").append('"').append(name).append("\":[");
            first = false;
            for (int i = 0; i < blockPoints.size(); i++) {
                int[] p = blockPoints.get(i);
                float value = random.sampleBlockValueUncached(function.value(), p[0], p[1], p[2]);
                out.append(i == 0 ? "" : ",").append(Float.floatToRawIntBits(value));
            }
            out.append(']');
        }
        out.append("},\"biomes\":[");
        var resolver = biomes.createResolver(random.createClimateSampler(SamplerContext.EMPTY_UNCACHED));
        for (int i = 0; i < blockPoints.size(); i++) {
            int[] p = blockPoints.get(i);
            String biome = resolver.getNoiseBiome(p[0] >> 2, p[1] >> 2, p[2] >> 2).unwrapKey()
                .map(k -> k.identifier().toString()).orElse("?");
            out.append(i == 0 ? "" : ",").append('"').append(biome).append('"');
        }
        out.append("],\"columns\":[");
        for (int i = 0; i < Math.min(blockPoints.size(), 64); i++) {
            int[] p = blockPoints.get(i);
            NoiseColumn column = generator.getBaseColumn(p[0], p[2], height, random);
            StringBuilder s = new StringBuilder();
            for (int y = -64; y < 320; y++) {
                BlockState state = column.getBlock(y);
                s.append(state == null ? '?' : state.isAir() ? 'a' : state.is(Blocks.WATER) ? 'w'
                    : state.is(Blocks.LAVA) ? 'l' : state.is(Blocks.STONE) ? 's' : 'o');
            }
            out.append(i == 0 ? "" : ",").append("[").append(p[0]).append(',').append(p[2]).append(",\"")
                .append(s).append("\"]");
        }
        out.append("]}");
        try (FileWriter file = new FileWriter(args[2])) {
            file.write(out.toString());
        }
    }
}
