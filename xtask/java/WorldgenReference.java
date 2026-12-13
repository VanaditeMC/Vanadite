// Development-time helper for `cargo xtask worldgen-compare`: samples the official overworld noise
// generator for one seed (terrain height, surface biome, open cave space, spawn chunk) as JSON.
// It runs against the official server jar, starts no server, writes no world and is never shipped.

import java.io.FileWriter;

import net.minecraft.SharedConstants;
import net.minecraft.core.Holder;
import net.minecraft.core.HolderLookup;
import net.minecraft.core.registries.Registries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LevelHeightAccessor;
import net.minecraft.world.level.levelgen.NoiseColumn;
import net.minecraft.world.level.biome.MultiNoiseBiomeSource;
import net.minecraft.world.level.biome.MultiNoiseBiomeSourceParameterLists;
import net.minecraft.world.level.biome.NoiseBiomeResolver;
import net.minecraft.world.level.levelgen.Heightmap;
import net.minecraft.world.level.levelgen.NoiseBasedChunkGenerator;
import net.minecraft.world.level.levelgen.NoiseGeneratorSettings;
import net.minecraft.world.level.levelgen.RandomState;
import net.minecraft.world.level.levelgen.densityfunction.SamplerContext;

public class WorldgenReference {
    public static void main(String[] args) throws Exception {
        long seed = Long.parseLong(args[0]);
        int radius = Integer.parseInt(args[1]);
        int step = Integer.parseInt(args[2]);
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
        NoiseBiomeResolver resolver =
            biomes.createResolver(random.createClimateSampler(SamplerContext.EMPTY_UNCACHED));
        ChunkPos origin = generator.getOrigin(random);

        StringBuilder samples = new StringBuilder();
        for (int x = -radius; x <= radius; x += step) {
            for (int z = -radius; z <= radius; z += step) {
                // Topmost terrain block, ignoring water.
                int top = generator.getFirstOccupiedHeight(x, z, Heightmap.Types.OCEAN_FLOOR_WG, height, random);
                String biome = resolver.getNoiseBiome(x >> 2, (top + 1) >> 2, z >> 2).unwrapKey()
                    .map(k -> k.identifier().toString()).orElse("?");
                // Open space (air or fluid) from y -56 to 8 blocks below the surface: noise caves
                // and aquifers; carvers run later and are not included.
                NoiseColumn column = generator.getBaseColumn(x, z, height, random);
                int open = 0, total = 0;
                for (int y = -56; y < top - 8; y++) {
                    total++;
                    if (!column.isSolid(y)) open++;
                }
                if (samples.length() > 0) samples.append(',');
                samples.append('[').append(x).append(',').append(z).append(',').append(top).append(",\"")
                    .append(biome).append("\",").append(open).append(',').append(total).append(']');
            }
        }
        try (FileWriter out = new FileWriter(args[3])) {
            out.write("{\"seed\":" + seed + ",\"origin\":[" + origin.x() + "," + origin.z()
                + "],\"samples\":[" + samples + "]}");
        }
    }
}
