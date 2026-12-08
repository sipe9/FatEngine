// D-011 spike: the spike interface over Box3D v0.1.0.
//
// Save and restore use Box3D's internal world snapshot (world_snapshot.h), the one its replay
// player uses for keyframes. Box3D has no public save/restore API yet, so this file is compiled
// with Box3D's own sources and reaches into them: this is the patch the spike is judging.
#include "spike.h"

#include "box3d/box3d.h"
#include "box3d/collision.h"

#include "core.h"
#include "physics_world.h"
#include "recording.h"
#include "recording_replay.h"
#include "world_snapshot.h"

#include <string.h>

struct FeSpikeWorld
{
	b3WorldId world;
	FeSpikeConfig config;
	int subSteps;

	b3BodyId* bodies; // by spike index
	int count;
	int capacity;
	int* indexOf; // spike index by body id index1, -1 when none
	int indexCapacity;

	// Save/restore: the recording only holds the geometry registry the snapshot interns into.
	b3Recording* registry;
	b3RecBuffer image;
};

static void* fe_b3_enqueue( b3TaskCallback* task, void* taskContext, void* userContext, const char* taskName )
{
	(void)taskName;
	FeSpikeWorld* w = (FeSpikeWorld*)userContext;
	return w->config.enqueue( (FeTaskFn*)task, taskContext, w->config.user );
}

static void fe_b3_finish( void* userTask, void* userContext )
{
	FeSpikeWorld* w = (FeSpikeWorld*)userContext;
	w->config.finish( userTask, w->config.user );
}

FeSpikeWorld* fe_b3_create( const FeSpikeConfig* config )
{
	FeSpikeWorld* w = (FeSpikeWorld*)b3AllocZeroed( sizeof( FeSpikeWorld ) );
	w->config = *config;
	w->subSteps = config->subSteps > 0 ? config->subSteps : 4;

	b3WorldDef def = b3DefaultWorldDef();
	def.gravity = (b3Vec3){ 0.0f, -10.0f, 0.0f };
	def.workerCount = (uint32_t)( config->workers > 0 ? config->workers : 1 );
	if ( config->enqueue != NULL && def.workerCount > 1 )
	{
		def.enqueueTask = fe_b3_enqueue;
		def.finishTask = fe_b3_finish;
		def.userTaskContext = w;
	}
	w->world = b3CreateWorld( &def );
	return w;
}

void fe_b3_destroy( FeSpikeWorld* w )
{
	b3DestroyWorld( w->world );
	if ( w->registry != NULL )
	{
		b3DestroyRecording( w->registry );
	}
	b3RecBufFree( &w->image );
	b3Free( w->bodies, (size_t)w->capacity * sizeof( b3BodyId ) );
	b3Free( w->indexOf, (size_t)w->indexCapacity * sizeof( int ) );
	b3Free( w, sizeof( FeSpikeWorld ) );
}

int fe_b3_add_box( FeSpikeWorld* w, int dynamic, const double pos[3], const float rot[4], const float half[3],
				   float friction, float density )
{
	b3BodyDef bodyDef = b3DefaultBodyDef();
	bodyDef.type = dynamic ? b3_dynamicBody : b3_staticBody;
	bodyDef.position.x = pos[0];
	bodyDef.position.y = pos[1];
	bodyDef.position.z = pos[2];
	bodyDef.rotation = (b3Quat){ { rot[0], rot[1], rot[2] }, rot[3] };
	b3BodyId id = b3CreateBody( w->world, &bodyDef );

	b3ShapeDef shapeDef = b3DefaultShapeDef();
	shapeDef.density = density;
	shapeDef.baseMaterial.friction = friction;
	b3BoxHull box = b3MakeBoxHull( half[0], half[1], half[2] );
	b3CreateHullShape( id, &shapeDef, &box.base );

	if ( w->count == w->capacity )
	{
		int capacity = w->capacity < 64 ? 64 : 2 * w->capacity;
		w->bodies = (b3BodyId*)b3GrowAlloc( w->bodies, w->capacity * (int)sizeof( b3BodyId ), capacity * (int)sizeof( b3BodyId ) );
		w->capacity = capacity;
	}
	if ( id.index1 >= w->indexCapacity )
	{
		int capacity = 2 * id.index1 + 64;
		w->indexOf = (int*)b3GrowAlloc( w->indexOf, w->indexCapacity * (int)sizeof( int ), capacity * (int)sizeof( int ) );
		for ( int i = w->indexCapacity; i < capacity; ++i )
		{
			w->indexOf[i] = -1;
		}
		w->indexCapacity = capacity;
	}
	w->indexOf[id.index1] = w->count;
	w->bodies[w->count] = id;
	return w->count++;
}

void fe_b3_optimize( FeSpikeWorld* w )
{
	(void)w;
}

void fe_b3_step( FeSpikeWorld* w, float dt )
{
	b3World_Step( w->world, dt, w->subSteps );
}

void fe_b3_body( FeSpikeWorld* w, int index, FeSpikeBody* out )
{
	b3BodyId id = w->bodies[index];
	b3Pos p = b3Body_GetPosition( id );
	b3Quat q = b3Body_GetRotation( id );
	b3Vec3 v = b3Body_GetLinearVelocity( id );
	b3Vec3 a = b3Body_GetAngularVelocity( id );
	out->pos[0] = p.x;
	out->pos[1] = p.y;
	out->pos[2] = p.z;
	out->rot[0] = q.v.x;
	out->rot[1] = q.v.y;
	out->rot[2] = q.v.z;
	out->rot[3] = q.s;
	out->lin[0] = v.x;
	out->lin[1] = v.y;
	out->lin[2] = v.z;
	out->ang[0] = a.x;
	out->ang[1] = a.y;
	out->ang[2] = a.z;
}

int fe_b3_awake_count( FeSpikeWorld* w )
{
	return b3World_GetAwakeBodyCount( w->world );
}

void fe_b3_raycast( FeSpikeWorld* w, const double origin[3], const float translation[3], FeSpikeHit* out )
{
	b3Pos o;
	o.x = origin[0];
	o.y = origin[1];
	o.z = origin[2];
	b3Vec3 t = { translation[0], translation[1], translation[2] };
	b3RayResult r = b3World_CastRayClosest( w->world, o, t, b3DefaultQueryFilter() );
	memset( out, 0, sizeof( *out ) );
	out->body = -1;
	if ( r.hit == false )
	{
		return;
	}
	b3BodyId body = b3Shape_GetBody( r.shapeId );
	out->hit = 1;
	out->body = body.index1 < w->indexCapacity ? w->indexOf[body.index1] : -1;
	out->fraction = r.fraction;
	out->point[0] = r.point.x;
	out->point[1] = r.point.y;
	out->point[2] = r.point.z;
	out->normal[0] = r.normal.x;
	out->normal[1] = r.normal.y;
	out->normal[2] = r.normal.z;
}

size_t fe_b3_save( FeSpikeWorld* w, const uint8_t** data )
{
	if ( w->registry == NULL )
	{
		w->registry = b3CreateRecording( 0 );
	}
	w->image.size = 0;
	b3SerializeWorld( b3GetWorldFromId( w->world ), &w->image, w->registry );
	*data = w->image.data;
	return (size_t)w->image.size;
}

int fe_b3_restore( FeSpikeWorld* w, const uint8_t* data, size_t size )
{
	if ( w->registry == NULL )
	{
		return 0;
	}
	// The snapshot names geometry by registry id: hand the restore one slot per registry entry,
	// borrowing the registry's bytes (meshes and height fields point at them afterwards).
	b3GeometryRegistry* reg = &w->registry->registry;
	b3RecReader rdr = { 0 };
	rdr.replayWorldId = w->world;
	rdr.ok = true;
	rdr.slotCount = reg->count;
	rdr.slots = (b3RegistrySlot*)b3AllocZeroed( (size_t)( reg->count > 0 ? reg->count : 1 ) * sizeof( b3RegistrySlot ) );
	for ( int i = 0; i < reg->count; ++i )
	{
		rdr.slots[i].kind = reg->entries[i].kind;
		rdr.slots[i].byteCount = reg->entries[i].byteCount;
		rdr.slots[i].bytes = reg->entries[i].bytes;
	}
	bool ok = b3DeserializeIntoShell( data, (int)size, b3GetWorldFromId( w->world ), &rdr );
	// Compounds would hold a live copy here; the spike has none.
	b3Free( rdr.slots, (size_t)( reg->count > 0 ? reg->count : 1 ) * sizeof( b3RegistrySlot ) );
	return ok ? 1 : 0;
}
