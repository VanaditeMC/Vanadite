// Development-time helper for `cargo xtask extract-data`: writes block properties that the
// official data generator does not report (hardness, light, collision, sound set) as JSON.
// It runs against the official server jar and is never shipped.

import java.io.FileWriter;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.EmptyBlockGetter;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.phys.AABB;
import net.minecraft.world.phys.shapes.VoxelShape;

public class BlockProperties {
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        Map<String, Integer> shapeIds = new HashMap<>();
        List<String> shapes = new ArrayList<>();
        StringBuilder blocks = new StringBuilder();
        StringBuilder states = new StringBuilder();
        for (Block block : BuiltInRegistries.BLOCK) {
            if (blocks.length() > 0) blocks.append(',');
            blocks.append('"').append(BuiltInRegistries.BLOCK.getKey(block)).append("\":[")
                .append(block.defaultDestroyTime()).append(',')
                .append(block.getExplosionResistance()).append(',')
                .append(block.defaultBlockState().requiresCorrectToolForDrops() ? 1 : 0).append(',')
                .append(block.getFriction()).append(',')
                .append(block.defaultBlockState().getSounds().map(k -> "\"" + k.identifier() + "\"").orElse("null"))
                .append(']');
            for (BlockState state : block.getStateDefinition().getPossibleStates()) {
                if (!state.getSounds().equals(block.defaultBlockState().getSounds())) {
                    System.err.println("sound set differs by state: " + state);
                }
                VoxelShape shape = state.getCollisionShape(EmptyBlockGetter.INSTANCE, BlockPos.ZERO);
                StringBuilder boxes = new StringBuilder("[");
                for (AABB b : shape.toAabbs()) {
                    if (boxes.length() > 1) boxes.append(',');
                    boxes.append('[').append(b.minX).append(',').append(b.minY).append(',').append(b.minZ)
                        .append(',').append(b.maxX).append(',').append(b.maxY).append(',').append(b.maxZ).append(']');
                }
                String key = boxes.append(']').toString();
                Integer id = shapeIds.get(key);
                if (id == null) {
                    id = shapes.size();
                    shapeIds.put(key, id);
                    shapes.add(key);
                }
                if (states.length() > 0) states.append(',');
                states.append('[').append(Block.getId(state)).append(',')
                    .append(state.getLightEmission()).append(',')
                    .append(state.getLightDampening()).append(',')
                    .append(state.propagatesSkylightDown() ? 1 : 0).append(',')
                    .append(state.canBeReplaced() ? 1 : 0).append(',')
                    .append(state.canOcclude() ? 1 : 0).append(',')
                    .append(id).append(']');
            }
        }
        try (FileWriter out = new FileWriter(args[0])) {
            out.write("{\"blocks\":{" + blocks + "},\"states\":[" + states + "],\"shapes\":[" + String.join(",", shapes) + "]}");
        }
    }
}
